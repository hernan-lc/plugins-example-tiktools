#![forbid(unsafe_code)]
// Release plugin executables must not allocate a console on Windows; the
// host launches them with CREATE_NO_WINDOW and talks over piped stdio.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use serde_json::{json, Value};
use tiktools_plugin_sdk::prelude::*;
use tiktools_textintel_plugin::{
    repetition_tts_decision, TextIntelProcessor, TextIntelSettings, WarmupSnapshot,
};

#[derive(Default)]
struct TextIntelPlugin {
    processor: TextIntelProcessor,
    /// Fingerprint of the last progress event sent, so `poll` only emits
    /// on transitions (edge-triggered, like the TTS loader): loading
    /// once, one terminal ready, no steady-state spam.
    last_progress: Option<String>,
}

impl TextIntelPlugin {
    /// Edge-triggered warmup progress for the host progress toast: the
    /// host republishes `plugin.progress` poll events (capability
    /// `ui.progress`), so the component learns the engine is loading or
    /// ready instead of inferring it from expiring enrich calls.
    fn progress_event(&mut self) -> Option<PluginEvent> {
        let report = progress_report(&self.processor.warmup_snapshot());
        edge_progress_event(&mut self.last_progress, report)
    }
}

/// Maps the engine warmup state to the host progress shape: fractional
/// `progress` only where a fraction is known (ready = 1.0), never a
/// `percent` field (the host parser requires `progress` in 0..=1).
fn progress_report(snapshot: &WarmupSnapshot) -> Option<(&'static str, Option<f32>, String)> {
    match snapshot {
        WarmupSnapshot::Idle => None,
        WarmupSnapshot::Loading => Some((
            "loading",
            None,
            "Loading text intelligence engine".to_owned(),
        )),
        WarmupSnapshot::Ready(_) => Some((
            "ready",
            Some(1.0),
            "Text intelligence engine is ready".to_owned(),
        )),
        WarmupSnapshot::Failed(_, error) => Some((
            "failed",
            None,
            format!("Text intelligence engine failed to load: {error}"),
        )),
    }
}

fn edge_progress_event(
    last_progress: &mut Option<String>,
    report: Option<(&'static str, Option<f32>, String)>,
) -> Option<PluginEvent> {
    let Some((status, progress, message)) = report else {
        *last_progress = None;
        return None;
    };
    let bucket = progress
        .map(|value| ((value * 100.0).round() as u32).to_string())
        .unwrap_or_else(|| "-".to_owned());
    let fingerprint = format!("{status}|{bucket}|{message}");
    if last_progress.as_deref() == Some(fingerprint.as_str()) {
        return None;
    }
    *last_progress = Some(fingerprint);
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

impl Plugin for TextIntelPlugin {
    fn initialize(&mut self, _context: &PluginContext) -> PluginResult<()> {
        // Build the default engine on a side thread: the first-build cost
        // (seconds cold) must not block the serialized process loop, or
        // every call queued behind it expires its 250ms budget and
        // escalates the host circuit breaker. Enrichments pass through
        // until the build lands; see `TextIntelProcessor::start_warmup`.
        self.processor
            .start_warmup(TextIntelSettings::default().engine_mode);
        Ok(())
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
        if request.processor_id == "textintel.repetition-decision" {
            let settings = TextIntelSettings::from_value(&request.settings);
            return Ok(EventEnrichmentResult {
                decision: repetition_tts_decision(&request.event, settings.repetition_filter),
                ..Default::default()
            });
        }
        let comment = request
            .input("message", "/data/comment")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let nickname = request
            .input("display-name", "/user/nickname")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let unique_id = request
            .input("unique-id", "/user/uniqueId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut logs = Vec::new();
        let (annotations, views) = self.processor.enrich_texts(
            &request.settings,
            comment,
            nickname,
            unique_id,
            &mut logs,
        )?;
        // The update syntax is deliberate (SDK forward compatibility); see below.
        #[allow(clippy::needless_update)]
        Ok(EventEnrichmentResult {
            annotations,
            views,
            logs,
            // TextIntel is pure evidence extraction. Struct-update syntax keeps
            // the extractor compatible with the pinned public SDK while host
            // versions that carry an optional decision proposal default it to
            // `None`.
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_declares_evidence_and_repetition_decision_processors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
        let source = std::fs::read_to_string(path).unwrap();
        let manifest = tiktools_plugin_api::manifest::PluginManifest::from_json_str(&source)
            .unwrap_or_else(|error| panic!("manifest should parse: {error}"));
        assert_eq!(manifest.id, "textintel");
        assert_eq!(manifest.version.to_string(), "0.4.0");
        assert_eq!(manifest.processor_types.len(), 2);
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "events.enrich"));
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "events.decide"));
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "ui.progress"));
        for processor in &manifest.processor_types {
            tiktools_plugin_api::manifest::validate_processor_type(processor)
                .unwrap_or_else(|error| panic!("processor should validate: {error}"));
        }
        assert!(manifest.processor_types.iter().any(|processor| {
            processor["id"] == "textintel.analyze" && processor["stage"] == "evidence"
        }));
        assert!(manifest.processor_types.iter().any(|processor| {
            processor["id"] == "textintel.repetition-decision" && processor["stage"] == "decision"
        }));
    }

    #[test]
    fn warmup_progress_reports_loading_ready_and_failed() {
        use tiktools_textintel_plugin::EngineMode;
        assert!(progress_report(&WarmupSnapshot::Idle).is_none());

        let (status, progress, _) = progress_report(&WarmupSnapshot::Loading).unwrap();
        assert_eq!(status, "loading");
        assert_eq!(progress, None);

        let (status, progress, _) =
            progress_report(&WarmupSnapshot::Ready(EngineMode::ProductionLocalLite)).unwrap();
        assert_eq!(status, "ready");
        assert_eq!(progress, Some(1.0));

        let (status, progress, message) = progress_report(&WarmupSnapshot::Failed(
            EngineMode::ProductionLocalLite,
            "build exploded".to_owned(),
        ))
        .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(progress, None);
        assert!(message.contains("build exploded"), "{message}");
    }

    #[test]
    fn warmup_progress_is_edge_triggered_and_terminal_ready_fires_once() {
        use tiktools_textintel_plugin::EngineMode;
        let mut last_progress = None;

        let loading = edge_progress_event(
            &mut last_progress,
            progress_report(&WarmupSnapshot::Loading),
        )
        .expect("loading transition emits");
        assert_eq!(loading.event_type, "plugin.progress");
        assert_eq!(loading.data["status"], "loading");
        assert!(loading.data.get("progress").is_none());
        assert!(loading.data.get("percent").is_none());

        // Steady state repeats nothing.
        assert!(edge_progress_event(
            &mut last_progress,
            progress_report(&WarmupSnapshot::Loading),
        )
        .is_none());

        let ready = edge_progress_event(
            &mut last_progress,
            progress_report(&WarmupSnapshot::Ready(EngineMode::ProductionLocalLite)),
        )
        .expect("ready transition emits");
        assert_eq!(ready.data["status"], "ready");
        assert_eq!(ready.data["progress"], 1.0);

        // Ready is terminal: one event is enough, the toast dismisses.
        assert!(edge_progress_event(
            &mut last_progress,
            progress_report(&WarmupSnapshot::Ready(EngineMode::ProductionLocalLite)),
        )
        .is_none());
    }

    #[test]
    fn poll_without_warmup_emits_no_progress() {
        let mut plugin = TextIntelPlugin::default();
        assert!(plugin.progress_event().is_none());
    }
}

tiktools_process_plugin!(TextIntelPlugin);
