#![forbid(unsafe_code)]
// Release plugin executables must not allocate a console on Windows; the
// host launches them with CREATE_NO_WINDOW and talks over piped stdio.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};
use tiktools_plugin_sdk::prelude::*;
use tiktools_moderation_plugin::{
    decision::moderation_decision, model, moderation_annotation, BackgroundLoader,
    LoaderSnapshot, ModerationClassifier, ModerationSettings,
};
use tiktools_moderation_plugin::tokenizer::Tokenizer;

#[derive(Debug, Clone, PartialEq, Default)]
enum DownloadState {
    #[default]
    Idle,
    Downloading { file: String, written: u64, total: u64 },
    Ready,
    Failed(String),
}

fn scoped_data_dir(root: &Path) -> PathBuf {
    if root.file_name().is_some_and(|name| name == "moderation") {
        root.to_owned()
    } else {
        root.join("moderation")
    }
}

#[derive(Default)]
struct ModerationPlugin {
    data_dir: Option<PathBuf>,
    /// Single-flight background classifier load. The first load
    /// (tokenizer, ONNX session and warmup inference, ~10s cold) runs on
    /// a side thread so it never blocks the serialized process loop;
    /// enrichment passes through until the classifier is ready.
    loader: Arc<BackgroundLoader<Arc<Mutex<ModerationClassifier>>>>,
    download: Arc<Mutex<DownloadState>>,
    last_progress: Option<String>,
}

/// Maps the download and classifier-loader states to the host progress
/// shape. Full readiness only: `ready` requires the classifier itself,
/// not merely downloaded files. Fractional `progress` (0..=1) is reported
/// for downloads and ready; there is no `percent` field (the host parser
/// requires `progress`).
fn moderation_progress_report(
    download: &DownloadState,
    classifier: &LoaderSnapshot,
    model_present: bool,
) -> Option<(&'static str, Option<f32>, String)> {
    match download {
        DownloadState::Downloading { written, total, .. } => {
            let percent = if *total > 0 {
                (written * 100 / total).min(100)
            } else {
                0
            };
            let fraction = if *total > 0 {
                (*written as f32 / *total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            return Some((
                "downloading",
                Some(fraction),
                format!("Downloading moderation model ({percent}%)"),
            ));
        }
        DownloadState::Failed(error) => {
            return Some((
                "failed",
                None,
                format!("Moderation model download failed: {error}"),
            ));
        }
        DownloadState::Idle | DownloadState::Ready => {}
    }
    match classifier {
        LoaderSnapshot::Loading => Some((
            "loading",
            None,
            "Loading moderation classifier".to_owned(),
        )),
        LoaderSnapshot::Ready => Some((
            "ready",
            Some(1.0),
            "Moderation model is ready".to_owned(),
        )),
        LoaderSnapshot::Failed(error) => Some((
            "failed",
            None,
            format!("Moderation classifier failed to load: {error}"),
        )),
        LoaderSnapshot::NotStarted => {
            if model_present || matches!(download, DownloadState::Ready) {
                Some((
                    "loading",
                    None,
                    "Loading moderation classifier".to_owned(),
                ))
            } else {
                None
            }
        }
    }
}

impl ModerationPlugin {
    fn dir(&self) -> PluginResult<PathBuf> {
        self.data_dir
            .clone()
            .ok_or_else(|| PluginError::other("plugin data directory is not initialized"))
    }

    fn model_dir(&self) -> PluginResult<PathBuf> {
        Ok(model::model_dir(&self.dir()?))
    }

    /// Non-blocking classifier access for the enrich/stage path: ready
    /// value when loaded, otherwise `None` (pass-through) after spawning
    /// the single background load when the model files are present. A
    /// failed load is retried in the background by the next event, so a
    /// download finishing mid-stream needs no restart.
    fn classifier_pass_through(&mut self) -> Option<Arc<Mutex<ModerationClassifier>>> {
        if let Some(classifier) = self.loader.get_ready() {
            return Some(classifier);
        }
        if self.loader.snapshot() == LoaderSnapshot::Loading {
            return None;
        }
        let model_dir = self.model_dir().ok()?;
        if !model::model_present(&model_dir) {
            return None;
        }
        self.loader
            .try_get_or_start(move || load_classifier(&model_dir))
    }

    /// Blocking classifier access for the explicit classify action, whose
    /// manifest timeout (15s) is sized for a cold load. Waits for the
    /// in-flight background load instead of starting a second session.
    fn classifier_blocking(&mut self) -> PluginResult<Arc<Mutex<ModerationClassifier>>> {
        if let Some(classifier) = self.loader.get_ready() {
            return Ok(classifier);
        }
        let model_dir = self.model_dir()?;
        if !model::model_present(&model_dir) && self.loader.snapshot() == LoaderSnapshot::NotStarted
        {
            return Err(PluginError::other(
                "moderation model is not ready; run prepare and wait",
            ));
        }
        self.loader
            .get_blocking(
                move || load_classifier(&model_dir),
                std::time::Duration::from_secs(12),
            )
            .map_err(PluginError::other)
    }

    fn prepare(&mut self) -> PluginResult<ActionResult> {
        {
            let state = self.download.lock().expect("download state");
            if matches!(*state, DownloadState::Downloading { .. }) {
                return Ok(ActionResult::summary("Download already in progress").result(json!({
                    "status": "downloading",
                })));
            }
        }
        let model_dir = self.model_dir()?;
        if model::model_present(&model_dir) {
            *self.download.lock().expect("download state") = DownloadState::Ready;
            // Warm the classifier in the background too: prepare is the
            // explicit user signal that moderation will be used.
            let _ = self.classifier_pass_through();
            return Ok(ActionResult::summary("Moderation model is ready").result(json!({
                "status": "ready",
                "cached": true,
            })));
        }
        let state = Arc::clone(&self.download);
        *state.lock().expect("download state") = DownloadState::Downloading {
            file: String::new(),
            written: 0,
            total: model::MODEL_FILES.iter().map(|file| file.size).sum(),
        };
        thread::spawn(move || {
            let result = download_all(&model_dir, &state);
            let mut guard = state.lock().expect("download state");
            *guard = match result {
                Ok(()) => DownloadState::Ready,
                Err(error) => DownloadState::Failed(format!("{error:#}")),
            };
        });
        Ok(ActionResult::summary("Moderation model download started").result(json!({
            "status": "downloading",
        })))
    }

    fn status(&mut self) -> PluginResult<ActionResult> {
        let model_dir = self.model_dir()?;
        let state = self.download.lock().expect("download state").clone();
        let files: Vec<Value> = model::MODEL_FILES
            .iter()
            .map(|file| {
                let present = model_dir
                    .join(file.name)
                    .metadata()
                    .is_ok_and(|meta| meta.len() == file.size);
                json!({"name": file.name, "size": file.size, "present": present})
            })
            .collect();
        // Start the background load when the files are present but the
        // loader was never triggered (e.g. a download that just finished),
        // so status reports true readiness instead of a stale snapshot.
        // A failed loader is left alone here: enrichment retries it, and
        // status must keep reporting the failure until then.
        if self.loader.snapshot() == LoaderSnapshot::NotStarted {
            let _ = self.classifier_pass_through();
        }
        let classifier = self.loader.snapshot();
        let (classifier_status, classifier_error) = match &classifier {
            LoaderSnapshot::NotStarted => ("not-started", None),
            LoaderSnapshot::Loading => ("loading", None),
            LoaderSnapshot::Ready => ("ready", None),
            LoaderSnapshot::Failed(error) => ("failed", Some(error.clone())),
        };
        let present = model::model_present(&model_dir);
        // Overall status is full readiness: `ready` only once the
        // classifier is loaded, `loading` while it warms up.
        let (status, detail) = match &state {
            DownloadState::Downloading { file, written, total } => (
                "downloading",
                json!({"file": file, "written": written, "total": total}),
            ),
            DownloadState::Failed(error) => ("failed", json!({"error": error})),
            DownloadState::Idle | DownloadState::Ready => match &classifier {
                LoaderSnapshot::Loading => ("loading", json!({"modelPresent": present})),
                LoaderSnapshot::Ready => ("ready", json!(null)),
                LoaderSnapshot::Failed(error) => {
                    ("failed", json!({"error": error, "modelPresent": present}))
                }
                LoaderSnapshot::NotStarted => {
                    if present {
                        ("loading", json!({"modelPresent": present}))
                    } else {
                        ("missing", json!(null))
                    }
                }
            },
        };
        Ok(ActionResult::summary(format!("Moderation model: {status}")).result(json!({
            "status": status,
            "detail": detail,
            "classifierStatus": classifier_status,
            "classifierError": classifier_error,
            "classifierReady": classifier_status == "ready",
            "files": files,
            "modelDir": model_dir,
        })))
    }

    fn classify_text(&mut self, call: &ActionCall) -> PluginResult<ActionResult> {
        let mut rendered = Value::Object(call.config().clone());
        render_templates(&mut rendered, &call.event);
        let config = rendered.as_object().expect("config object");
        let text = config
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if text.is_empty() {
            return Err(PluginError::invalid_request("text is required"));
        }
        let settings = ModerationSettings::from_value(&Value::Null);
        let classifier = self.classifier_blocking()?;
        let evidence = classifier
            .lock()
            .expect("classifier")
            .classify(&text, &settings)
            .map_err(|error| PluginError::other(format!("classification failed: {error}")))?;
        Ok(ActionResult::summary(format!("Severity: {}", evidence.severity))
            .result(evidence.to_json()))
    }

    /// Edge-triggered progress over the whole readiness arc: one event
    /// per percent while downloading, then loading while the classifier
    /// warms up, one terminal ready/failed event, nothing while missing.
    fn progress_event(&mut self) -> Option<PluginEvent> {
        let download = self.download.lock().expect("download state").clone();
        // Start the background load when files are present but the loader
        // was never triggered (a download that just finished), so the arc
        // reaches `loading` without waiting for the next chat event. Only
        // from `NotStarted`: retrying a `Failed` loader here would flip
        // failed -> loading every poll and hide the failure; enrichment
        // owns the retry.
        if !matches!(download, DownloadState::Downloading { .. })
            && self.loader.snapshot() == LoaderSnapshot::NotStarted
        {
            let _ = self.classifier_pass_through();
        }
        let classifier = self.loader.snapshot();
        let model_present = classifier == LoaderSnapshot::NotStarted
            && self
                .model_dir()
                .is_ok_and(|dir| model::model_present(&dir));
        let Some((status, progress, message)) =
            moderation_progress_report(&download, &classifier, model_present)
        else {
            self.last_progress = None;
            return None;
        };
        let bucket = progress
            .map(|value| ((value * 100.0).round() as u32).to_string())
            .unwrap_or_else(|| "-".to_owned());
        let fingerprint = format!("{status}|{bucket}|{message}");
        if self.last_progress.as_deref() == Some(fingerprint.as_str()) {
            return None;
        }
        self.last_progress = Some(fingerprint);
        let mut data = json!({
            "status": status,
            "message": message,
        });
        if let Some(progress) = progress {
            data["progress"] = json!(progress);
        }
        Some(PluginEvent {
            event_type: "plugin.progress".to_owned(),
            data,
        })
    }
}

/// Loads the classifier on the loader thread, then runs one throwaway
/// classification so first-inference costs (WebGPU shader compile, engine
/// caches) are paid during warmup instead by the first real event.
fn load_classifier(model_dir: &Path) -> Result<Arc<Mutex<ModerationClassifier>>, String> {
    let tokenizer = Tokenizer::from_file(&model_dir.join("tokenizer.json"))
        .map_err(|error| error.to_string())?;
    let mut classifier = ModerationClassifier::load(model_dir, tokenizer)
        .map_err(|error| format!("could not load the model: {error}"))?;
    match classifier.classify("warm up", &ModerationSettings::default()) {
        Ok(_) => eprintln!("moderation: classifier warmed up"),
        Err(error) => {
            eprintln!("moderation: warmup classification failed ({error}); continuing")
        }
    }
    Ok(Arc::new(Mutex::new(classifier)))
}

fn download_all(model_dir: &Path, state: &Arc<Mutex<DownloadState>>) -> anyhow::Result<()> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("tiktools-moderation/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(600))
        .build()?;
    let total: u64 = model::MODEL_FILES.iter().map(|file| file.size).sum();
    let mut base = 0_u64;
    for file in model::MODEL_FILES {
        let name = file.name.to_owned();
        model::download_model_file(&client, model_dir, file, |written| {
            if let Ok(mut guard) = state.lock() {
                *guard = DownloadState::Downloading {
                    file: name.clone(),
                    written: base + written,
                    total,
                };
            }
        })?;
        base += file.size;
    }
    Ok(())
}

impl Plugin for ModerationPlugin {
    fn initialize(&mut self, _context: &PluginContext) -> PluginResult<()> {
        let data_dir = scoped_data_dir(&tiktools_plugin_sdk::process::data_dir()?);
        fs::create_dir_all(&data_dir)
            .map_err(|error| PluginError::other(format!("could not create data directory: {error}")))?;
        self.data_dir = Some(data_dir);
        // Start the ~10s cold load (session + warmup inference) on a side
        // thread now, while the host is still starting other plugins.
        // Enrichment passes through until it lands instead of blocking
        // the serialized loop and expiring every queued call's budget.
        let _ = self.classifier_pass_through();
        Ok(())
    }

    fn action(&mut self, _context: &PluginContext, call: ActionCall) -> PluginResult<ActionResult> {
        match call.action_type() {
            Some("moderation.prepare") => self.prepare(),
            Some("moderation.status") => self.status(),
            Some("moderation.classify") => self.classify_text(&call),
            Some(action) => Err(PluginError::unsupported(action)),
            None => Err(PluginError::invalid_request("action has no typeId")),
        }
    }

    fn poll(&mut self, _context: &PluginContext) -> PluginResult<PollResult> {
        let mut result = PollResult::default();
        if let Some(event) = self.progress_event() {
            result = result.event(event);
        }
        Ok(result)
    }

    fn enrich(
        &mut self,
        _context: &PluginContext,
        request: EventEnrichmentRequest,
    ) -> PluginResult<EventEnrichmentResult> {
        let settings = ModerationSettings::from_value(&request.settings);
        if request.processor_id == "moderation.decision" {
            return Ok(EventEnrichmentResult {
                decision: moderation_decision(&request.event, &settings),
                ..Default::default()
            });
        }
        if !settings.enabled {
            return Ok(EventEnrichmentResult::default());
        }
        let comment = request
            .input("message", "/data/comment")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if comment.trim().is_empty() {
            return Ok(EventEnrichmentResult::default());
        }
        // A missing, still-loading, or failed model must never break the
        // chat pipeline: enrichment passes through quietly (starting or
        // retrying the background load when the files are present) until
        // the classifier is ready. Classification behavior once ready is
        // unchanged.
        let classifier = match self.classifier_pass_through() {
            Some(classifier) => classifier,
            None => return Ok(EventEnrichmentResult::default()),
        };
        let evidence = match classifier
            .lock()
            .expect("classifier")
            .classify(comment, &settings)
        {
            Ok(evidence) => evidence,
            Err(error) => {
                return Ok(EventEnrichmentResult {
                    logs: vec![format!("moderation classification skipped: {error:#}")],
                    ..Default::default()
                })
            }
        };
        let mut annotations = serde_json::Map::new();
        if let Value::Object(payload) = moderation_annotation(&evidence) {
            annotations.insert("provider".to_owned(), Value::Object(payload));
        }
        Ok(EventEnrichmentResult {
            annotations,
            ..Default::default()
        })
    }
}

fn render_templates(value: &mut Value, event: &Value) {
    match value {
        Value::String(text) if text.contains("{{") => *text = render_string(text, event),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| render_templates(item, event)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| render_templates(item, event)),
        _ => {}
    }
}

fn render_string(source: &str, event: &Value) -> String {
    let mut output = String::new();
    let mut rest = source;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let expression = &rest[start + 2..];
        let Some(end) = expression.find("}}") else {
            output.push_str(&rest[start..]);
            return output;
        };
        if let Some(value) = read_event_path(event, expression[..end].trim()) {
            match value {
                Value::Null => {}
                Value::String(text) => output.push_str(text),
                other => output.push_str(&other.to_string()),
            }
        }
        rest = &expression[end + 2..];
    }
    output.push_str(rest);
    output
}

fn read_event_path<'a>(event: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = event;
    for part in path.strip_prefix("event.").unwrap_or(path).split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn manifest_declares_moderation_processors_and_actions() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
        let source = std::fs::read_to_string(path).unwrap();
        let manifest = tiktools_plugin_api::manifest::PluginManifest::from_json_str(&source)
            .unwrap_or_else(|error| panic!("manifest should parse: {error}"));
        assert_eq!(manifest.id, "moderation");
        assert_eq!(manifest.version.to_string(), "0.2.0");
        assert_eq!(manifest.processor_types.len(), 2);
        for processor in &manifest.processor_types {
            tiktools_plugin_api::manifest::validate_processor_type(processor)
                .unwrap_or_else(|error| panic!("processor should validate: {error}"));
        }
        assert!(manifest.processor_types.iter().any(|processor| {
            processor["id"] == "moderation.analyze" && processor["stage"] == "evidence"
        }));
        assert!(manifest.processor_types.iter().any(|processor| {
            processor["id"] == "moderation.decision" && processor["stage"] == "decision"
        }));
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "events.enrich"));
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "ui.progress"));
    }

    #[test]
    fn progress_report_covers_the_full_readiness_arc() {
        // Downloading reports the fractional progress the host parser
        // accepts (never a `percent` field), ahead of any loader state.
        let downloading = DownloadState::Downloading {
            file: "model.onnx".to_owned(),
            written: 50,
            total: 100,
        };
        let (status, progress, message) =
            moderation_progress_report(&downloading, &LoaderSnapshot::NotStarted, false)
                .unwrap();
        assert_eq!(status, "downloading");
        assert_eq!(progress, Some(0.5));
        assert!(message.contains("50%"), "{message}");

        // A failed download is terminal progress, ahead of the loader.
        let (status, progress, message) = moderation_progress_report(
            &DownloadState::Failed("connection reset".to_owned()),
            &LoaderSnapshot::NotStarted,
            false,
        )
        .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(progress, None);
        assert!(message.contains("connection reset"), "{message}");

        // Downloaded files alone are NOT ready: the classifier must load.
        let (status, progress, _) = moderation_progress_report(
            &DownloadState::Ready,
            &LoaderSnapshot::Loading,
            true,
        )
        .unwrap();
        assert_eq!(status, "loading");
        assert_eq!(progress, None);

        let (status, progress, _) = moderation_progress_report(
            &DownloadState::Ready,
            &LoaderSnapshot::Ready,
            true,
        )
        .unwrap();
        assert_eq!(status, "ready");
        assert_eq!(progress, Some(1.0));

        // A loader failure is reported once, with its error.
        let (status, _, message) = moderation_progress_report(
            &DownloadState::Idle,
            &LoaderSnapshot::Failed("session exploded".to_owned()),
            true,
        )
        .unwrap();
        assert_eq!(status, "failed");
        assert!(message.contains("session exploded"), "{message}");

        // Nothing downloaded and nothing loading: stay silent.
        assert!(
            moderation_progress_report(
                &DownloadState::Idle,
                &LoaderSnapshot::NotStarted,
                false,
            )
            .is_none()
        );
    }

    #[test]
    fn progress_events_are_edge_triggered_with_fractional_progress() {
        let mut plugin = ModerationPlugin::default();
        *plugin.download.lock().unwrap() = DownloadState::Downloading {
            file: "model.onnx".to_owned(),
            written: 1,
            total: 4,
        };
        let event = plugin.progress_event().expect("first download tick emits");
        assert_eq!(event.event_type, "plugin.progress");
        assert_eq!(event.data["status"], "downloading");
        assert_eq!(event.data["progress"], 0.25);
        assert!(event.data.get("percent").is_none());
        // Same bucket again: no repeat.
        assert!(plugin.progress_event().is_none());
    }

    #[test]
    fn progress_event_reports_a_failed_classifier_load_once() {
        let mut plugin = ModerationPlugin::default();
        let _ = plugin
            .loader
            .try_get_or_start(|| Err("session exploded".to_owned()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(plugin.loader.snapshot(), LoaderSnapshot::Failed(_)) {
            assert!(Instant::now() < deadline, "load never settled as failed");
            std::thread::sleep(Duration::from_millis(2));
        }
        let event = plugin.progress_event().expect("failure emits once");
        assert_eq!(event.data["status"], "failed");
        assert!(event.data["message"]
            .as_str()
            .unwrap_or_default()
            .contains("session exploded"));
        assert!(plugin.progress_event().is_none());
    }
}

tiktools_process_plugin!(ModerationPlugin);
