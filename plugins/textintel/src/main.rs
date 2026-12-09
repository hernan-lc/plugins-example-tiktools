#![forbid(unsafe_code)]
// Release plugin executables must not allocate a console on Windows; the
// host launches them with CREATE_NO_WINDOW and talks over piped stdio.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use serde_json::Value;
use tiktools_plugin_sdk::prelude::*;
use tiktools_textintel_plugin::{repetition_tts_decision, TextIntelProcessor, TextIntelSettings};

#[derive(Default)]
struct TextIntelPlugin {
    processor: TextIntelProcessor,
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
    #[test]
    fn manifest_declares_evidence_and_repetition_decision_processors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
        let source = std::fs::read_to_string(path).unwrap();
        let manifest = tiktools_plugin_api::manifest::PluginManifest::from_json_str(&source)
            .unwrap_or_else(|error| panic!("manifest should parse: {error}"));
        assert_eq!(manifest.id, "textintel");
        assert_eq!(manifest.version.to_string(), "0.3.0");
        assert_eq!(manifest.processor_types.len(), 2);
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "events.enrich"));
        assert!(manifest
            .capabilities
            .iter()
            .any(|capability| capability == "events.decide"));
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
}

tiktools_process_plugin!(TextIntelPlugin);
