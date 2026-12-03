#![forbid(unsafe_code)]
// Release plugin executables must not allocate a console on Windows; the
// host launches them with CREATE_NO_WINDOW and talks over piped stdio.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use serde_json::Value;
use tiktools_plugin_sdk::prelude::*;
use tiktools_textintel_plugin::TextIntelProcessor;

#[derive(Default)]
struct TextIntelPlugin {
    processor: TextIntelProcessor,
}

impl Plugin for TextIntelPlugin {
    fn enrich(
        &mut self,
        _context: &PluginContext,
        request: EventEnrichmentRequest,
    ) -> PluginResult<EventEnrichmentResult> {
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

tiktools_process_plugin!(TextIntelPlugin);
