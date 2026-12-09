//! Engine orchestration for the TextIntel processor.
//!
//! [`TextIntelProcessor`] owns the textintel engine plus the bounded analysis
//! caches. It decides *what* gets analyzed and *when* caches invalidate;
//! [`crate::mapping`] owns rendering fingerprints into annotations and views.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
};

use serde_json::{json, Map, Value};
use tiktools_plugin_sdk::{PluginError, PluginResult, TextView};

use crate::{
    cache::BoundedCache,
    mapping::{self, INTEL_SCHEMA_VERSION},
    repetition::{
        annotation_value as repetition_annotation_value, repetitive_pattern_score,
        RepetitionTracker,
    },
    settings::{EngineMode, TextIntelSettings},
};

/// Builds the textintel engine for one mode. `production-local-lite` and
/// `production-local` share the graceful local preset in this build: without
/// the heavy transformer/espeak/ANN features compiled in, unavailable pieces
/// degrade and are reported by diagnostics instead of failing.
pub fn build_engine(mode: EngineMode) -> PluginResult<textintel::TextIntelligence> {
    match mode {
        EngineMode::Default => Ok(textintel::TextIntelligence::default()),
        EngineMode::ProductionLocalLite | EngineMode::ProductionLocal => {
            // The rebus beam clones the accumulated candidate text per
            // expansion, so its cost grows quadratically with token count
            // and text length (measured: a 21-token leet-dense message costs
            // ~110ms at the upstream width of 20, ~45ms at 8; a 40-token one
            // ~353ms vs ~139ms). Chat-length decoding does not need the
            // wide beam, so narrow it for the production presets. The
            // `default` mode above keeps the stock engine untouched.
            let config = textintel::EngineConfig {
                beam_width: 8,
                ..Default::default()
            };
            textintel::TextIntelligence::builder()
                .config(config)
                .production_local()
                .build()
                .map_err(|error| {
                    PluginError::other(format!("could not build the textintel engine: {error}"))
                })
        }
    }
}

/// Longest same-character run fed to the engine. The upstream rebus
/// decoder tokenizes punctuation floods into per-character tokens and its
/// beam clones the accumulated text per expansion, so cost grows
/// quadratically with run length (measured first-seen: 420 `!` ≈ 1.25s,
/// 80 ≈ 54ms, 20 ≈ 8ms). Collapsing runs above this cap to the cap bounds
/// that cost (~5ms) while leaving ordinary elongated chat words
/// (`hoooola`) and every other current input untouched: no normal word
/// repeats one character nine times. The annotation `normalized`/`tts`
/// text derives from the collapsed analysis input; repetition evidence
/// still sees a maximal flood pattern, and the raw comment stays intact
/// on the event itself.
const MAX_ANALYSIS_RUN_CHARS: usize = 8;

/// Collapses same-character runs longer than [`MAX_ANALYSIS_RUN_CHARS`]
/// down to the cap. Returns the input unchanged (borrowed copy) when no
/// run exceeds the cap.
fn collapse_long_runs(text: &str) -> String {
    let mut run = 1usize;
    let mut previous: Option<char> = None;
    let mut needs_collapse = false;
    for ch in text.chars() {
        if Some(ch) == previous {
            run += 1;
            needs_collapse |= run > MAX_ANALYSIS_RUN_CHARS;
        } else {
            run = 1;
            previous = Some(ch);
        }
    }
    if !needs_collapse {
        return text.to_owned();
    }
    let mut collapsed = String::with_capacity(text.len());
    let mut run = 0usize;
    let mut previous: Option<char> = None;
    for ch in text.chars() {
        if Some(ch) == previous {
            run += 1;
            if run > MAX_ANALYSIS_RUN_CHARS {
                continue;
            }
        } else {
            run = 1;
            previous = Some(ch);
        }
        collapsed.push(ch);
    }
    collapsed
}

/// Background engine-build state. The process loop is single-threaded, so
/// a synchronous first build (measured ~1.5s warm-page, ~6.4s cold in the
/// staged binary) blocks every queued call behind it; their 250ms budgets
/// expire in the host queue and escalate the circuit breaker. Building on
/// a side thread and passing enrichment through until ready keeps the
/// pipe free. Only one build runs at a time: transitions out of `Idle` /
/// same-mode `Failed` are the only spawn points.
enum EngineWarmup {
    Idle,
    Loading,
    Ready(EngineMode, Box<textintel::TextIntelligence>),
    Failed(EngineMode, String),
}

/// Observable warmup state for progress reporting. `Ready` covers both an
/// engine already installed by enrichment and one warmed in the background
/// slot but not yet taken, so the process `poll` can report full readiness
/// without consuming the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum WarmupSnapshot {
    Idle,
    Loading,
    Ready(EngineMode),
    Failed(EngineMode, String),
}

fn lock_warmup(slot: &Mutex<EngineWarmup>) -> MutexGuard<'_, EngineWarmup> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn spawn_warmup_thread(slot: Arc<Mutex<EngineWarmup>>, mode: EngineMode) {
    std::thread::spawn(move || {
        let outcome = build_engine(mode).map(|engine| {
            // Pay lazy first-use costs (provider/resource initialization
            // inside the first analyze, ~0.8s measured) here, not on the
            // first real event after the build lands.
            let _ = engine.analyze("warm up");
            engine
        });
        let mut guard = lock_warmup(&slot);
        *guard = match outcome {
            Ok(engine) => EngineWarmup::Ready(mode, Box::new(engine)),
            Err(error) => {
                eprintln!(
                    "textintel: engine warmup for {} failed: {error}",
                    mode.as_str()
                );
                EngineWarmup::Failed(mode, error.to_string())
            }
        };
    });
}

/// Whether [`TextIntelProcessor::ensure_engine`] has a usable engine or
/// the caller should pass this event through while a warmup build runs.
enum EngineReadiness {
    Ready,
    Loading,
}

/// Cache key covering the FULL input text. Analysis runs on a truncated
/// prefix, but keying by that prefix would collide long messages that share
/// one: the length plus a hash of the complete text keeps every distinct
/// input distinct.
fn cache_key(prefix: &str, full_text: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    full_text.hash(&mut hasher);
    format!("{prefix}:{}:{:016x}", full_text.len(), hasher.finish())
}

/// Stateful TextIntel processor: lazy engine plus generation-scoped caches.
/// The settings digest is the cache generation — any analysis-affecting
/// setting change clears both caches before the next event.
pub struct TextIntelProcessor {
    engine: Option<(EngineMode, textintel::TextIntelligence)>,
    warmup: Arc<Mutex<EngineWarmup>>,
    settings_digest: Option<String>,
    comment_cache: BoundedCache,
    name_cache: BoundedCache,
    repetition_tracker: RepetitionTracker,
}

impl Default for TextIntelProcessor {
    fn default() -> Self {
        Self {
            engine: None,
            warmup: Arc::new(Mutex::new(EngineWarmup::Idle)),
            settings_digest: None,
            comment_cache: BoundedCache::new(64),
            name_cache: BoundedCache::new(256),
            repetition_tracker: RepetitionTracker::default(),
        }
    }
}

impl TextIntelProcessor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops all cached analyses without touching the engine. Diagnostics and
    /// benchmarks use this to measure cold analysis; production code relies
    /// on the settings-digest generation instead.
    pub fn clear_caches(&mut self) {
        self.comment_cache.clear();
        self.name_cache.clear();
        self.repetition_tracker.clear();
    }

    /// Starts a background engine build for `mode` when none is running
    /// or ready for it. The plugin calls this from `initialize` so the
    /// multi-second first build overlaps process start instead of
    /// blocking the first event; enrichments pass through until the
    /// build lands (see [`Self::enrich_texts`]). A no-op while a build
    /// is loading or an engine is already warmed, so concurrent triggers
    /// never duplicate the build.
    pub fn start_warmup(&self, mode: EngineMode) {
        let spawn = {
            let mut slot = lock_warmup(&self.warmup);
            let spawn = matches!(&*slot, EngineWarmup::Idle)
                || matches!(&*slot, EngineWarmup::Failed(failed, _) if *failed == mode);
            if spawn {
                *slot = EngineWarmup::Loading;
            }
            spawn
        };
        if spawn {
            spawn_warmup_thread(Arc::clone(&self.warmup), mode);
        }
    }

    /// Non-consuming warmup state for progress reporting (the process
    /// `poll`). An installed engine wins over the background slot; a
    /// warmed-but-untaken engine in the slot also reports `Ready`, which
    /// is correct readiness even though enrichment has not consumed it
    /// yet. Direct library callers that never call [`Self::start_warmup`]
    /// keep the synchronous lazy build in `ensure_engine` untouched.
    pub fn warmup_snapshot(&self) -> WarmupSnapshot {
        if let Some((mode, _)) = &self.engine {
            return WarmupSnapshot::Ready(*mode);
        }
        match &*lock_warmup(&self.warmup) {
            EngineWarmup::Idle => WarmupSnapshot::Idle,
            EngineWarmup::Loading => WarmupSnapshot::Loading,
            EngineWarmup::Ready(mode, _) => WarmupSnapshot::Ready(*mode),
            EngineWarmup::Failed(mode, error) => WarmupSnapshot::Failed(*mode, error.clone()),
        }
    }

    /// Makes an engine for `mode` available, or reports `Loading` when a
    /// background warmup (or a background retry after a failed warmup) is
    /// still running. Without a prior [`Self::start_warmup`] this keeps
    /// the original lazy synchronous build, so direct library callers,
    /// benchmarks, and tests see unchanged behavior.
    fn ensure_engine(&mut self, mode: EngineMode) -> PluginResult<EngineReadiness> {
        if matches!(&self.engine, Some((current, _)) if *current == mode) {
            return Ok(EngineReadiness::Ready);
        }
        enum Step {
            TakeWarmed,
            PassThrough,
            RetryInBackground,
            BuildNow,
        }
        let step = {
            let slot = lock_warmup(&self.warmup);
            match &*slot {
                EngineWarmup::Ready(warmed, _) if *warmed == mode => Step::TakeWarmed,
                EngineWarmup::Ready(..) => Step::BuildNow,
                EngineWarmup::Loading => Step::PassThrough,
                EngineWarmup::Failed(failed, _) if *failed == mode => Step::RetryInBackground,
                _ => Step::BuildNow,
            }
        };
        match step {
            Step::TakeWarmed => {
                let mut slot = lock_warmup(&self.warmup);
                if let EngineWarmup::Ready(_, engine) =
                    std::mem::replace(&mut *slot, EngineWarmup::Idle)
                {
                    self.engine = Some((mode, *engine));
                }
                drop(slot);
                // The slot changed under us (only possible when a failed
                // warmup's retry landed meanwhile): build synchronously
                // rather than reporting Ready without an engine.
                if self.engine.is_none() {
                    self.engine = Some((mode, build_engine(mode)?));
                }
                Ok(EngineReadiness::Ready)
            }
            Step::PassThrough => Ok(EngineReadiness::Loading),
            Step::RetryInBackground => {
                {
                    let mut slot = lock_warmup(&self.warmup);
                    *slot = EngineWarmup::Loading;
                }
                spawn_warmup_thread(Arc::clone(&self.warmup), mode);
                Ok(EngineReadiness::Loading)
            }
            Step::BuildNow => {
                // A warmed engine for a different mode is stale for this
                // request; drop the slot so it cannot be taken later by
                // mistake, then build synchronously as before.
                {
                    let mut slot = lock_warmup(&self.warmup);
                    if matches!(&*slot, EngineWarmup::Ready(..)) {
                        *slot = EngineWarmup::Idle;
                    }
                }
                self.engine = Some((mode, build_engine(mode)?));
                Ok(EngineReadiness::Ready)
            }
        }
    }

    /// Analyzes one event's texts and returns the stable annotations plus
    /// text views. Pure over its inputs except for the bounded caches, which
    /// invalidate whenever the settings digest changes.
    pub fn enrich_texts(
        &mut self,
        settings_value: &Value,
        comment: &str,
        nickname: &str,
        unique_id: &str,
        logs: &mut Vec<String>,
    ) -> PluginResult<(Map<String, Value>, BTreeMap<String, TextView>)> {
        let settings = TextIntelSettings::from_value(settings_value);
        let digest = settings.digest();
        if self.settings_digest.as_deref() != Some(digest.as_str()) {
            self.comment_cache.clear();
            self.name_cache.clear();
            self.repetition_tracker.clear();
            self.settings_digest = Some(digest);
        }
        if matches!(
            self.ensure_engine(settings.engine_mode)?,
            EngineReadiness::Loading
        ) {
            // Pass-through while a background warmup build runs: an empty
            // result merges nothing on the host (its raw-text TTS fallback
            // applies), and the serialized loop thread stays free for the
            // sibling decision processor and the next events instead of
            // queueing behind a multi-second build. Repetition history is
            // not observed for these events, matching the fail-open
            // timeout behavior this replaces — without the backoff storm.
            return Ok((Map::new(), BTreeMap::new()));
        }
        // Disjoint field borrows: the engine is immutable from here on.
        let engine = &self.engine.as_ref().expect("engine was just built").1;
        let mut annotations = Map::new();
        let mut views = BTreeMap::new();

        if settings.analyze_comments && !comment.trim().is_empty() {
            let (input, truncated) = mapping::truncate_chars(comment, settings.max_input_chars);
            let input = collapse_long_runs(&input);
            if truncated {
                logs.push(format!(
                    "comment truncated to {} characters",
                    settings.max_input_chars
                ));
            }
            let key = cache_key("c", comment);
            let mut annotation = match self.comment_cache.get(&key) {
                Some(cached) => cached,
                None => {
                    let fingerprint = engine.analyze(&input).map_err(|error| {
                        PluginError::other(format!("comment analysis failed: {error}"))
                    })?;
                    let annotation =
                        mapping::comment_annotation(&fingerprint, &input, truncated, &settings);
                    self.comment_cache.insert(key, annotation.clone());
                    annotation
                }
            };
            // Repetition is event history, not a property of one cached text:
            // assess it after the cache lookup so the second identical message
            // is visible as a repeat instead of reusing the first annotation.
            let character_repetition_score = annotation
                .pointer("/obfuscation/repetitionScore")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let assessment = self.repetition_tracker.observe(
                &input,
                unique_id,
                settings.repetition_window_seconds,
                settings.repetition_min_count,
            );
            annotation["repetition"] = repetition_annotation_value(
                assessment,
                repetitive_pattern_score(&input),
                character_repetition_score,
                settings.repetition_window_seconds,
                settings.repetition_min_count,
            );
            if let Some(view) = mapping::comment_view(&annotation) {
                views.insert("comment".to_owned(), view);
            }
            annotations.insert("comment".to_owned(), annotation);
        }

        let mut user = Map::new();
        if settings.analyze_nicknames && !nickname.trim().is_empty() {
            let (input, _) = mapping::truncate_chars(nickname, settings.max_input_chars);
            let input = collapse_long_runs(&input);
            let key = cache_key("n", nickname);
            let annotation = match self.name_cache.get(&key) {
                Some(cached) => cached,
                None => {
                    let fingerprint = engine.analyze(&input).map_err(|error| {
                        PluginError::other(format!("nickname analysis failed: {error}"))
                    })?;
                    let annotation = mapping::nickname_annotation(&fingerprint, &input, &settings);
                    self.name_cache.insert(key, annotation.clone());
                    annotation
                }
            };
            if let Some(view) = mapping::nickname_view(&annotation) {
                views.insert("nickname".to_owned(), view);
            }
            user.insert("nickname".to_owned(), annotation);
        }
        if settings.analyze_usernames && !unique_id.trim().is_empty() {
            let (input, _) = mapping::truncate_chars(unique_id, settings.max_input_chars);
            let input = collapse_long_runs(&input);
            let key = cache_key("u", unique_id);
            let annotation = match self.name_cache.get(&key) {
                Some(cached) => cached,
                None => {
                    let fingerprint = engine.analyze(&input).map_err(|error| {
                        PluginError::other(format!("handle analysis failed: {error}"))
                    })?;
                    let annotation = mapping::handle_annotation(&fingerprint, &settings);
                    self.name_cache.insert(key, annotation.clone());
                    annotation
                }
            };
            user.insert("uniqueId".to_owned(), annotation);
        }
        if !user.is_empty() {
            annotations.insert("user".to_owned(), Value::Object(user));
        }

        annotations.insert(
            "provider".to_owned(),
            provider_payload(engine, &settings, &annotations),
        );
        Ok((annotations, views))
    }
}

/// Compact provider-native payload derived from the already-built stable
/// annotations (no duplicate analysis).
fn provider_payload(
    engine: &textintel::TextIntelligence,
    settings: &TextIntelSettings,
    annotations: &Map<String, Value>,
) -> Value {
    let diagnostics = engine.diagnostics();
    let comment = annotations.get("comment");
    let nickname = annotations
        .get("user")
        .and_then(|user| user.get("nickname"));
    json!({
        "apiVersion": diagnostics.api_version,
        "schemaVersion": INTEL_SCHEMA_VERSION,
        "engineMode": settings.engine_mode.as_str(),
        "comment": {
            "topLanguage": comment.and_then(|comment| comment.pointer("/language/top")).cloned().unwrap_or(Value::Null),
            "languageConfidence": comment.and_then(|comment| comment.pointer("/language/confidence")).cloned().unwrap_or(Value::Null),
            "normalized": comment.and_then(|comment| comment.get("normalized")).cloned().unwrap_or(Value::Null),
            "obfuscationScore": comment.and_then(|comment| comment.pointer("/obfuscation/score")).cloned().unwrap_or(Value::Null),
            "repetition": comment.and_then(|comment| comment.pointer("/obfuscation/repetition")).cloned().unwrap_or(Value::Null),
            "repetitionEvidence": comment.and_then(|comment| comment.get("repetition")).cloned().unwrap_or(Value::Null),
            "rebusCandidate": comment.and_then(|comment| comment.get("rebus")).cloned().unwrap_or(Value::Null),
        },
        "nickname": {
            "topLanguage": nickname.and_then(|nickname| nickname.pointer("/language/top")).cloned().unwrap_or(Value::Null),
            "spokenCandidate": nickname.and_then(|nickname| nickname.pointer("/tts/text")).cloned().unwrap_or(Value::Null),
            "ipa": nickname.and_then(|nickname| nickname.pointer("/tts/phonetic/ipa")).cloned().unwrap_or(Value::Null),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn processor() -> TextIntelProcessor {
        TextIntelProcessor::new()
    }

    fn settings_json() -> Value {
        Value::Null
    }

    #[test]
    fn comment_annotation_keeps_raw_and_maps_channels() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let (annotations, views) = processor
            .enrich_texts(&settings_json(), "HOOOLAAA", "J0sé", "j0se_92", &mut logs)
            .unwrap();
        let comment = &annotations["comment"];
        assert_eq!(comment["composition"]["allCaps"], true);
        assert_eq!(comment["composition"]["elongated"], true);
        assert!(comment.get("language").is_some());
        assert!(comment.get("obfuscation").is_some());
        assert!(comment.get("spam").is_some());
        assert!(comment.get("tts").is_some());
        assert_eq!(comment["tts"]["speak"], true);
        assert!(!comment
            .get("normalized")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty());
        assert!(views.contains_key("comment"));

        let nickname = annotations
            .get("user")
            .and_then(|user| user.get("nickname"))
            .expect("nickname annotation");
        assert!(nickname.get("tts").is_some());
        // Handles stay unanalyzed by default.
        assert!(annotations
            .get("user")
            .and_then(|user| user.get("uniqueId"))
            .is_none());
    }

    #[test]
    fn deterministic_inputs_never_panic_and_stay_bounded() {
        let mut processor = processor();
        let mut logs = Vec::new();
        for comment in [
            "Fra🏠do",
            "salU2",
            "c0mpr4 ah0r4",
            "😂😂😂",
            "",
            "   ",
            "a",
            &"x".repeat(2_000),
            "héllo wörld \u{200b}\u{202a}bidirectional",
            "日本語のテスト",
            "مرحبا بالعالم",
        ] {
            let (annotations, _) = processor
                .enrich_texts(&settings_json(), comment, "Viewer", "viewer", &mut logs)
                .unwrap();
            if comment.trim().is_empty() {
                assert!(annotations.get("comment").is_none());
            } else {
                let payload = serde_json::to_vec(&annotations["comment"]).unwrap();
                assert!(payload.len() <= 32 * 1024, "{comment}");
                assert!(annotations["comment"].get("composition").is_some());
            }
        }
    }

    #[test]
    fn tts_falls_back_to_raw_on_weak_candidates() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let (annotations, _) = processor
            .enrich_texts(
                &json!({"minimumTtsConfidence": 1.0}),
                "zxqv kwyj",
                "zxqv",
                "zxqv",
                &mut logs,
            )
            .unwrap();
        let tts = &annotations["comment"]["tts"];
        assert_eq!(tts["text"], "zxqv kwyj");
        assert_eq!(tts["source"], "raw");
    }

    #[test]
    fn emoji_skip_policy_marks_speech_without_dropping_analysis() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let (annotations, views) = processor
            .enrich_texts(
                &json!({"emojiMode": "skip-message-if-emoji-only"}),
                "😂😂😂",
                "Viewer",
                "viewer",
                &mut logs,
            )
            .unwrap();
        assert_eq!(annotations["comment"]["composition"]["emojiOnly"], true);
        assert_eq!(annotations["comment"]["tts"]["speak"], false);
        assert_eq!(annotations["comment"]["tts"]["reason"], "emoji-only");
        // The policy travels in the canonical view: dropping it would let TTS
        // fall back to the raw emoji message.
        let view = views.get("comment").expect("skip-policy view");
        assert!(!view.speak);
        assert_eq!(view.reason.as_deref(), Some("emoji-only"));
        assert_eq!(view.source, "policy");
    }

    #[test]
    fn disabled_channels_are_omitted() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let (annotations, views) = processor
            .enrich_texts(
                &json!({
                    "analyzeComments": false,
                    "analyzeNicknames": false,
                    "rebus": false,
                    "spam": false,
                    "obfuscation": false,
                    "ttsCandidate": false,
                }),
                "hello",
                "Viewer",
                "viewer",
                &mut logs,
            )
            .unwrap();
        assert!(annotations.get("comment").is_none());
        assert!(annotations.get("user").is_none());
        assert!(views.is_empty());
        // The provider stamp is always present for provenance.
        assert!(annotations.get("provider").is_some());
    }

    #[test]
    fn long_messages_sharing_a_prefix_do_not_collide() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let prefix = "a".repeat(600);
        let first = format!("{prefix} one");
        let second = format!("{prefix} two");
        let (annotations, _) = processor
            .enrich_texts(&settings_json(), &first, "Viewer", "viewer", &mut logs)
            .unwrap();
        assert_eq!(annotations["comment"]["truncated"], true);
        let (annotations, _) = processor
            .enrich_texts(&settings_json(), &second, "Viewer", "viewer", &mut logs)
            .unwrap();
        assert_eq!(annotations["comment"]["truncated"], true);
        // Both truncate to the same 500-char prefix for analysis, but the
        // cache keys cover the full text, so the two inputs occupy two
        // distinct entries instead of colliding.
        assert_eq!(processor.comment_cache.len(), 2);
    }

    #[test]
    fn settings_change_invalidates_caches() {
        let mut processor = processor();
        let mut logs = Vec::new();
        processor
            .enrich_texts(&settings_json(), "hello", "Viewer", "viewer", &mut logs)
            .unwrap();
        assert_eq!(processor.comment_cache.len(), 1);
        // Same text, different analysis settings: the stale entry is dropped.
        processor
            .enrich_texts(
                &json!({"emojiMode": "remove"}),
                "hello",
                "Viewer",
                "viewer",
                &mut logs,
            )
            .unwrap();
        assert_eq!(processor.comment_cache.len(), 1);
    }

    #[test]
    fn repeated_comments_and_repetitive_patterns_are_evidence() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let (first, _) = processor
            .enrich_texts(
                &settings_json(),
                "hola comunidad",
                "Viewer",
                "viewer",
                &mut logs,
            )
            .unwrap();
        assert_eq!(first["comment"]["repetition"]["repeated"], false);
        let (second, _) = processor
            .enrich_texts(
                &settings_json(),
                "hola comunidad",
                "Viewer",
                "viewer",
                &mut logs,
            )
            .unwrap();
        assert_eq!(second["comment"]["repetition"]["repeated"], true);
        assert_eq!(second["comment"]["repetition"]["filtered"], true);
        let event = serde_json::json!({
            "intel": {"providers": {"textintel": second["provider"]}}
        });
        let decision = crate::repetition_tts_decision(&event, true).expect("repetition decision");
        assert_eq!(decision.reasons, vec!["repeated-comment"]);

        let (pattern, _) = processor
            .enrich_texts(&settings_json(), "jajajaja", "Viewer", "viewer", &mut logs)
            .unwrap();
        assert_eq!(pattern["comment"]["repetition"]["pattern"], true);
        assert_eq!(pattern["comment"]["repetition"]["filtered"], true);
    }

    #[test]
    fn nickname_phonetic_nests_without_overriting_spoken_selection() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let (annotations, views) = processor
            .enrich_texts(&settings_json(), "hi", "J0sé", "j0se", &mut logs)
            .unwrap();
        let tts = &annotations["user"]["nickname"]["tts"];
        assert!(tts.get("text").and_then(Value::as_str).is_some());
        // The old flat shape overwrote the spoken selection; phonetic
        // evidence now nests and the view carries it separately.
        assert!(tts.get("ipa").is_none());
        assert!(tts.get("dialect").is_none());
        let view = views.get("nickname").expect("nickname view");
        assert_eq!(view.text, tts["text"].as_str().unwrap_or_default());
        assert_eq!(
            view.language.as_deref(),
            tts.get("language").and_then(Value::as_str)
        );
        assert_eq!(
            view.confidence,
            tts.get("confidence").and_then(Value::as_f64)
        );
        if let Some(phonetic) = tts.get("phonetic") {
            let pronunciation = view.pronunciation.as_ref().expect("pronunciation");
            assert_eq!(
                pronunciation.ipa.as_deref(),
                phonetic.get("ipa").and_then(Value::as_str)
            );
            assert_eq!(
                pronunciation.dialect.as_deref(),
                phonetic.get("dialect").and_then(Value::as_str)
            );
            assert_eq!(
                pronunciation.confidence,
                phonetic.get("confidence").and_then(Value::as_f64)
            );
        }
    }

    #[test]
    fn warmup_loading_passes_through_without_analysis() {
        let mut processor = processor();
        *lock_warmup(&processor.warmup) = EngineWarmup::Loading;
        let mut logs = Vec::new();
        let (annotations, views) = processor
            .enrich_texts(&settings_json(), "hello", "Viewer", "viewer", &mut logs)
            .unwrap();
        // Empty maps merge nothing on the host: the event passes through
        // with its raw-text fallback while the build runs in background.
        assert!(annotations.is_empty());
        assert!(views.is_empty());
        // A second trigger must not spawn a duplicate build.
        processor.start_warmup(EngineMode::ProductionLocalLite);
        assert!(matches!(
            &*lock_warmup(&processor.warmup),
            EngineWarmup::Loading
        ));
    }

    #[test]
    fn warmup_failure_retries_in_background_on_next_event() {
        let mut processor = processor();
        *lock_warmup(&processor.warmup) =
            EngineWarmup::Failed(EngineMode::ProductionLocalLite, "boom".to_owned());
        let mut logs = Vec::new();
        let (annotations, views) = processor
            .enrich_texts(&settings_json(), "hello", "Viewer", "viewer", &mut logs)
            .unwrap();
        assert!(annotations.is_empty());
        assert!(views.is_empty());
        assert!(matches!(
            &*lock_warmup(&processor.warmup),
            EngineWarmup::Loading
        ));
    }

    #[test]
    fn warmup_snapshot_reports_loading_ready_and_failed_without_consuming() {
        let processor = processor();
        assert_eq!(processor.warmup_snapshot(), WarmupSnapshot::Idle);

        *lock_warmup(&processor.warmup) = EngineWarmup::Loading;
        assert_eq!(processor.warmup_snapshot(), WarmupSnapshot::Loading);

        // A warmed engine waiting in the slot reads as ready (full
        // readiness for progress), and peeking must not consume it:
        // enrichment still takes it afterwards.
        *lock_warmup(&processor.warmup) = EngineWarmup::Ready(
            EngineMode::ProductionLocalLite,
            Box::new(build_engine(EngineMode::Default).unwrap()),
        );
        assert_eq!(
            processor.warmup_snapshot(),
            WarmupSnapshot::Ready(EngineMode::ProductionLocalLite)
        );
        assert!(matches!(
            &*lock_warmup(&processor.warmup),
            EngineWarmup::Ready(..)
        ));

        *lock_warmup(&processor.warmup) =
            EngineWarmup::Failed(EngineMode::ProductionLocalLite, "build exploded".to_owned());
        assert_eq!(
            processor.warmup_snapshot(),
            WarmupSnapshot::Failed(
                EngineMode::ProductionLocalLite,
                "build exploded".to_owned()
            )
        );
    }

    #[test]
    fn warmup_snapshot_reports_installed_engine_as_ready() {
        let mut processor = processor();
        let mut logs = Vec::new();
        // Synchronous direct-library build (no background warmup started):
        // the installed engine still reports ready.
        processor
            .enrich_texts(&settings_json(), "hello", "Viewer", "viewer", &mut logs)
            .unwrap();
        assert_eq!(
            processor.warmup_snapshot(),
            WarmupSnapshot::Ready(EngineMode::ProductionLocalLite)
        );
    }

    #[test]
    fn punctuation_flood_is_run_collapsed_before_analysis() {
        let mut processor = processor();
        let mut logs = Vec::new();
        let flood = format!("{} mira esto", "!".repeat(200));
        let (annotations, _) = processor
            .enrich_texts(&settings_json(), &flood, "Viewer", "viewer", &mut logs)
            .unwrap();
        let normalized = annotations["comment"]["normalized"]
            .as_str()
            .expect("normalized text");
        assert!(
            !normalized.contains("!!!!!!!!!"),
            "run above the cap survived analysis: {normalized}"
        );
        assert!(annotations["comment"].get("composition").is_some());
        // The repetition pattern evidence still fires on the flood.
        assert_eq!(annotations["comment"]["repetition"]["pattern"], true);
    }

    #[test]
    fn collapse_leaves_short_runs_untouched() {
        assert_eq!(collapse_long_runs("hoooola"), "hoooola");
        assert_eq!(collapse_long_runs("😂😂😂"), "😂😂😂");
        assert_eq!(collapse_long_runs("!!!!!!!!"), "!!!!!!!!");
        assert_eq!(collapse_long_runs("!!!!!!!!!"), "!!!!!!!!");
        assert_eq!(collapse_long_runs("aabbaa"), "aabbaa");
    }
}
