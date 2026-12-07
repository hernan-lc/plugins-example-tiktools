//! Decision-stage suppression proposal for severe moderation verdicts.
//!
//! The proposal is narrow and configurable: severity evidence is always
//! published by the analyze processor, and this stage turns `high` (or
//! optionally `medium`) verdicts into feed/TTS suppression. The host stamps
//! and validates the proposal again before enforcing it.

use serde_json::Value;
use tiktools_plugin_api::{DecisionActor, DecisionTarget, EventDecision};

use crate::settings::{ModerationSettings, SeverityAction};

fn action_targets(action: SeverityAction) -> Vec<DecisionTarget> {
    match action {
        SeverityAction::None => Vec::new(),
        SeverityAction::Tts => vec![DecisionTarget::Tts],
        SeverityAction::FeedTts => vec![DecisionTarget::Feed, DecisionTarget::Tts],
    }
}

/// Builds the moderation proposal for one enriched event, or `None` when the
/// severity does not reach a configured threshold.
pub fn moderation_decision(event: &Value, settings: &ModerationSettings) -> Option<EventDecision> {
    if !settings.enabled {
        return None;
    }
    let evidence = event.pointer("/intel/providers/moderation/comment/moderation")?;
    let severity = evidence.get("severity").and_then(Value::as_str)?;
    let action = match severity {
        "high" => settings.high_severity_action,
        "medium" => settings.medium_severity_action,
        _ => SeverityAction::None,
    };
    let targets = action_targets(action);
    if targets.is_empty() {
        return None;
    }
    let mut decision = EventDecision::suppress(
        DecisionActor {
            kind: "processor".to_owned(),
            id: "moderation.decision".to_owned(),
        },
        targets,
    );
    decision.reasons = vec![format!("moderation-{severity}")];
    decision.evidence_refs = vec!["event.intel.providers.moderation.comment.moderation".to_owned()];
    decision.confidence = evidence
        .get("confidence")
        .and_then(Value::as_f64)
        .map(|value| value.clamp(0.0, 1.0));
    Some(decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event_with(severity: &str) -> Value {
        json!({"intel":{"providers":{"moderation":{"comment":{"moderation":{
            "severity": severity, "confidence": 0.87
        }}}}}})
    }

    #[test]
    fn high_severity_suppresses_feed_and_tts_by_default() {
        let settings = ModerationSettings::default();
        let decision = moderation_decision(&event_with("high"), &settings).unwrap();
        assert_eq!(
            decision.targets,
            vec![DecisionTarget::Feed, DecisionTarget::Tts]
        );
        assert_eq!(decision.reasons, vec!["moderation-high"]);
        assert_eq!(decision.confidence, Some(0.87));
    }

    #[test]
    fn medium_and_low_pass_by_default() {
        let settings = ModerationSettings::default();
        assert!(moderation_decision(&event_with("medium"), &settings).is_none());
        assert!(moderation_decision(&event_with("low"), &settings).is_none());
    }

    #[test]
    fn medium_action_is_configurable() {
        let settings = ModerationSettings {
            medium_severity_action: SeverityAction::Tts,
            ..Default::default()
        };
        let decision = moderation_decision(&event_with("medium"), &settings).unwrap();
        assert_eq!(decision.targets, vec![DecisionTarget::Tts]);
    }

    #[test]
    fn disabled_settings_never_propose() {
        let settings = ModerationSettings {
            enabled: false,
            ..Default::default()
        };
        assert!(moderation_decision(&event_with("high"), &settings).is_none());
    }

    #[test]
    fn missing_evidence_passes_through() {
        let settings = ModerationSettings::default();
        assert!(moderation_decision(&json!({"intel":{}}), &settings).is_none());
    }
}
