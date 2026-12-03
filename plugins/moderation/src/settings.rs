//! Lenient per-field settings parsing, mirroring the textintel plugin.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeverityAction {
    /// Classify and publish evidence only.
    None,
    /// Suppress the text-to-speech projection.
    Tts,
    /// Suppress both the feed projection and TTS.
    FeedTts,
}

impl SeverityAction {
    fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or_default() {
            "tts" => Self::Tts,
            "feed-tts" | "feed_tts" | "feed+tts" => Self::FeedTts,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModerationSettings {
    pub enabled: bool,
    pub max_input_chars: usize,
    /// When true, textintel normalization and rebus decoding rewrite the
    /// classifier input so obfuscated text is judged by its intended reading.
    pub use_textintel: bool,
    /// Minimum decode confidence to replace the raw text with the top rebus
    /// candidate. Lower values decode more aggressively.
    pub decode_confidence: f64,
    pub high_severity_action: SeverityAction,
    pub medium_severity_action: SeverityAction,
}

impl Default for ModerationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_input_chars: 220,
            use_textintel: true,
            decode_confidence: 0.55,
            high_severity_action: SeverityAction::FeedTts,
            medium_severity_action: SeverityAction::None,
        }
    }
}

impl ModerationSettings {
    pub fn from_value(value: &Value) -> Self {
        let defaults = Self::default();
        let get = |key: &str| value.get(key);
        let bool_or = |key: &str, fallback: bool| {
            get(key).and_then(Value::as_bool).unwrap_or(fallback)
        };
        let string = |key: &str| get(key).and_then(Value::as_str);
        Self {
            enabled: bool_or("enabled", defaults.enabled),
            max_input_chars: get("maxInputChars")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(defaults.max_input_chars)
                .clamp(32, 2000),
            use_textintel: bool_or("useTextintel", defaults.use_textintel),
            decode_confidence: get("decodeConfidence")
                .and_then(Value::as_f64)
                .unwrap_or(defaults.decode_confidence)
                .clamp(0.0, 1.0),
            high_severity_action: SeverityAction::parse(string("highSeverityAction"))
                .or_default_feed_tts(string("highSeverityAction")),
            medium_severity_action: SeverityAction::parse(string("mediumSeverityAction")),
        }
    }
}

impl SeverityAction {
    /// `highSeverityAction` defaults to feed+tts suppression when the key is
    /// absent entirely; an explicit `none` stays respected.
    fn or_default_feed_tts(self, raw: Option<&str>) -> Self {
        if raw.is_none() {
            SeverityAction::FeedTts
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_suppress_high_severity_everywhere() {
        let settings = ModerationSettings::from_value(&json!({}));
        assert_eq!(settings.high_severity_action, SeverityAction::FeedTts);
        assert_eq!(settings.medium_severity_action, SeverityAction::None);
        assert!(settings.use_textintel);
    }

    #[test]
    fn explicit_none_is_respected() {
        let settings = ModerationSettings::from_value(&json!({"highSeverityAction":"none"}));
        assert_eq!(settings.high_severity_action, SeverityAction::None);
    }
}
