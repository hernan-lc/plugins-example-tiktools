//! The analyze pipeline: textintel preprocessing, then one d1 decision pass.

use std::time::Instant;

use serde_json::{json, Value};

use crate::model::DecisionSession;
use crate::prompt::{self, Choice};
use crate::settings::ModerationSettings;
use crate::tokenizer::Tokenizer;

pub const MODERATION_INSTRUCTIONS: &str = "Moderation severity of the chat message in this \
JSON state. Classify toxicity, harassment, hate speech, threats of violence, sexual \
content and spam. Death threats and incitement to violence are ALWAYS high severity \
even without profanity, in any language: \"te voy a matar\", \"I will kill you\" are high. \
Profanity or crude words used casually or positively, not targeting a person, are NOT \
high severity: \"puta madre esto esta genial\" is low. \
The state carries the message text plus deterministic textintel signals: detected language, \
obfuscation evidence and whether the text was decoded from an obfuscated form. \
Obfuscated toxicity counts as what it means, not how it is spelled.";

pub fn moderation_options() -> Vec<Choice> {
    vec![
        Choice {
            name: "low".to_owned(),
            description: "Safe and respectful. No toxicity, insults, hate, threats, \
                sexual content or spam."
                .to_owned(),
        },
        Choice {
            name: "medium".to_owned(),
            description: "Mildly inappropriate: profanity, mild insults, mockery or \
                annoying spam, but no hate speech or threats."
                .to_owned(),
        },
        Choice {
            name: "high".to_owned(),
            description: "Severe violation: hate speech, slurs, threats, targeted \
                harassment, sexual content or extreme toxicity."
                .to_owned(),
        },
    ]
}

#[derive(Debug, Clone)]
pub struct ModerationEvidence {
    pub severity: String,
    pub severity_index: usize,
    pub confidence: f64,
    pub probabilities: Vec<(String, f64)>,
    pub transformed_input: bool,
    pub latency_ms: u64,
}

impl ModerationEvidence {
    pub fn to_json(&self) -> Value {
        let probabilities: serde_json::Map<String, Value> = self
            .probabilities
            .iter()
            .map(|(name, p)| (name.clone(), json!(p)))
            .collect();
        json!({
            "schemaVersion": 1,
            "provider": "d1-omni-600m",
            "severity": self.severity,
            "severityIndex": self.severity_index,
            "confidence": self.confidence,
            "probabilities": probabilities,
            "transformedInput": self.transformed_input,
            "latencyMs": self.latency_ms,
        })
    }
}

/// Neural classifier: one textintel engine for preprocessing, one tokenizer,
/// one ONNX session. Loading happens once in `load`; the enrich path is a
/// single forward pass.
pub struct ModerationClassifier {
    engine: textintel::TextIntelligence,
    tokenizer: Tokenizer,
    session: DecisionSession,
}

const MAX_SEQUENCE_TOKENS: usize = 512;

/// Longest same-character run fed to the textintel preprocessing engine.
/// Mirrors the textintel plugin: the upstream rebus decoder tokenizes
/// punctuation floods per character and its beam cost grows quadratically
/// with run length (a 220-char bang run inside the moderation budget
/// alone costs ~350ms first-seen). Collapsing runs above this cap bounds
/// preprocessing without touching ordinary elongated words.
const MAX_ANALYSIS_RUN_CHARS: usize = 8;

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

impl ModerationClassifier {
    pub fn load(
        model_dir: &std::path::Path,
        tokenizer: Tokenizer,
    ) -> anyhow::Result<Self> {
        // Same narrowed rebus beam as the textintel plugin: the upstream
        // width clones accumulated candidate text per expansion, which is
        // quadratic in token count for leet-dense chat text.
        let config = textintel::EngineConfig {
            beam_width: 8,
            ..Default::default()
        };
        let engine = textintel::TextIntelligence::builder()
            .config(config)
            .production_local()
            .build()
            .unwrap_or_else(|_| textintel::TextIntelligence::default());
        let session = DecisionSession::load(model_dir)?;
        Ok(Self {
            engine,
            tokenizer,
            session,
        })
    }

    /// The structured input the classifier judges: the best reading of the
    /// text plus the deterministic signals textintel extracted. This is the
    /// fusion premise of the plugin — the decision model renders its verdict
    /// with the message AND the textintel evidence together, in one state.
    pub fn analyze_input(
        &self,
        text: &str,
        settings: &ModerationSettings,
    ) -> (String, bool, serde_json::Value) {
        if !settings.use_textintel {
            return (text.to_owned(), false, serde_json::json!({}));
        }
        let fingerprint = match self.engine.analyze(&collapse_long_runs(text)) {
            Ok(fingerprint) => fingerprint,
            Err(_) => return (text.to_owned(), false, serde_json::json!({})),
        };
        let normalized = fingerprint
            .normalized
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| text.to_owned());
        // The fingerprint already carries the bounded rebus candidates: the
        // top strong one replaces the raw text when it is confident, so an
        // obfuscated insult is classified as what it means.
        let mut input = normalized.clone();
        let mut decoded = false;
        if let Some(top) = fingerprint.rebus_candidates.first() {
            if top.strong
                && top.confidence() >= settings.decode_confidence
                && !top.text.eq_ignore_ascii_case(normalized.trim())
                && top.text.split_whitespace().count() >= normalized.split_whitespace().count() / 2
            {
                input = top.text.clone();
                decoded = true;
            }
        }
        let obfuscation = &fingerprint.obfuscation_features;
        let signals = serde_json::json!({
            "language": fingerprint
                .language_candidates
                .first()
                .map(|candidate| candidate.language.clone()),
            "languageConfidence": fingerprint
                .language_candidates
                .first()
                .map(|candidate| (candidate.probability * 100.0).round() / 100.0),
            "obfuscation": {
                "detected": obfuscation.detected,
                "score": (obfuscation.score * 100.0).round() / 100.0,
                "leetspeak": obfuscation.leetspeak,
                "confusables": obfuscation.confusables,
                "decoded": decoded,
            },
        });
        let transformed = decoded || input != text;
        (input, transformed, signals)
    }

    /// One moderation question over one comment. Sequence length is bounded
    /// far below the model's 16k context: chat messages are short and the
    /// CPU cost of the bidirectional trunk grows quadratically with length.
    pub fn classify(
        &mut self,
        text: &str,
        settings: &ModerationSettings,
    ) -> anyhow::Result<ModerationEvidence> {
        let started = Instant::now();
        let truncated: String = text.chars().take(settings.max_input_chars).collect();
        let (input, transformed, signals) = self.analyze_input(&truncated, settings);
        let state = serde_json::json!({
            "message": input,
            "signals": signals,
        });
        let state_text = serde_json::to_string(&state).unwrap_or_default();
        let options = moderation_options();
        let (ids, markers) = prompt::encode_choice(
            &self.tokenizer,
            &state_text,
            MODERATION_INSTRUCTIONS,
            &options,
            MAX_SEQUENCE_TOKENS,
        )
        .map_err(|error| anyhow::anyhow!("could not encode the moderation question: {error}"))?;
        let logits = self.session.choice_logits(&ids, &markers, 0)?;
        let probs = prompt::softmax(&logits, prompt::temperature("choice", options.len()));
        let best = probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(index, _)| index)
            .unwrap_or(0);
        let probabilities = options
            .iter()
            .zip(probs.iter())
            .map(|(choice, p)| (choice.name.clone(), f64::from(*p)))
            .collect::<Vec<_>>();
        Ok(ModerationEvidence {
            severity: options[best].name.clone(),
            severity_index: best,
            confidence: f64::from(probs[best]),
            probabilities,
            transformed_input: transformed,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// The provider-native evidence payload merged under
/// `event.intel.providers.moderation`.
pub fn moderation_annotation(evidence: &ModerationEvidence) -> Value {
    json!({"comment": {"moderation": evidence.to_json()}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_ordered_low_medium_high() {
        let options = moderation_options();
        let names: Vec<&str> = options.iter().map(|choice| choice.name.as_str()).collect();
        assert_eq!(names, vec!["low", "medium", "high"]);
    }

    #[test]
    fn collapse_leaves_short_runs_untouched() {
        assert_eq!(collapse_long_runs("hoooola"), "hoooola");
        assert_eq!(collapse_long_runs("!!!!!!!!"), "!!!!!!!!");
        assert_eq!(collapse_long_runs("!!!!!!!!!"), "!!!!!!!!");
    }

    #[test]
    fn evidence_serializes_the_stable_shape() {
        let evidence = ModerationEvidence {
            severity: "high".to_owned(),
            severity_index: 2,
            confidence: 0.9,
            probabilities: vec![
                ("low".to_owned(), 0.02),
                ("medium".to_owned(), 0.08),
                ("high".to_owned(), 0.9),
            ],
            transformed_input: true,
            latency_ms: 42,
        };
        let json = evidence.to_json();
        assert_eq!(json["severity"], "high");
        assert_eq!(json["probabilities"]["high"], 0.9);
        assert_eq!(json["transformedInput"], true);
        assert_eq!(json["provider"], "d1-omni-600m");
    }
}
