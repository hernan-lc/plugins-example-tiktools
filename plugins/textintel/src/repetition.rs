//! Bounded repetition evidence and the narrow TTS decision it justifies.
//!
//! Two different signals are kept separate: a comment repeated in the recent
//! chat window, and a single comment whose own text is a repeated flooding
//! pattern. The decision builder consumes only those two signals — never the
//! broader spam/obfuscation scores — so the plugin does one moderation job.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tiktools_plugin_api::{DecisionActor, DecisionTarget, EventDecision};

const MAX_TRACKED_COMMENTS: usize = 128;
const PATTERN_COVERAGE_THRESHOLD: f64 = 0.6;

#[derive(Debug, Clone)]
struct RecentComment {
    key: String,
    user: String,
    at: Instant,
}

#[derive(Debug, Default)]
pub struct RepetitionTracker {
    recent: VecDeque<RecentComment>,
}

impl RepetitionTracker {
    pub fn clear(&mut self) {
        self.recent.clear();
    }

    /// Records the current comment and returns counts including that comment.
    /// The first occurrence is evidence but not a repeat; repeat suppression
    /// starts at the configured count (two by default).
    pub fn observe(
        &mut self,
        text: &str,
        unique_id: &str,
        window_seconds: u64,
        minimum_count: u64,
    ) -> RepetitionAssessment {
        let now = Instant::now();
        let window = Duration::from_secs(window_seconds.max(1));
        while self
            .recent
            .front()
            .is_some_and(|entry| now.duration_since(entry.at) > window)
        {
            self.recent.pop_front();
        }
        let key = normalized_key(text);
        let user = unique_id.trim().to_owned();
        let total_count = self.recent.iter().filter(|entry| entry.key == key).count() as u64 + 1;
        let same_user_count = self
            .recent
            .iter()
            .filter(|entry| entry.key == key && entry.user == user)
            .count() as u64
            + 1;
        self.recent.push_back(RecentComment { key, user, at: now });
        while self.recent.len() > MAX_TRACKED_COMMENTS {
            self.recent.pop_front();
        }
        RepetitionAssessment {
            total_count,
            same_user_count,
            repeated: total_count.max(same_user_count) >= minimum_count.max(2),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RepetitionAssessment {
    pub total_count: u64,
    pub same_user_count: u64,
    pub repeated: bool,
}

fn normalized_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Conservative repeated-pattern coverage in `[0, 1]`. It detects both
/// repeated whitespace-separated units (`hola hola hola`, `buy now buy now`)
/// and periodic compact tokens (`jajaja`, `!!!!!!`). Coverage instead of a
/// bare boolean keeps borderline evidence inspectable.
pub fn repetitive_pattern_score(text: &str) -> f64 {
    let tokens: Vec<String> = text
        .split_whitespace()
        .map(|token| token.to_lowercase())
        .collect();
    let token_score = repeated_token_coverage(&tokens);
    let compact_score = tokens
        .iter()
        .map(|token| repeated_char_unit_coverage(token))
        .fold(0.0, f64::max);
    token_score.max(compact_score).min(1.0)
}

pub fn is_repetitive_pattern(text: &str) -> bool {
    repetitive_pattern_score(text) >= PATTERN_COVERAGE_THRESHOLD
}

fn repeated_token_coverage(tokens: &[String]) -> f64 {
    if tokens.len() < 2 {
        return 0.0;
    }
    let mut best: f64 = 0.0;
    for unit_len in 1..=4.min(tokens.len() / 2) {
        let min_repeats = if unit_len == 1 { 3 } else { 2 };
        let mut index = 0;
        while index + unit_len * min_repeats <= tokens.len() {
            let unit = &tokens[index..index + unit_len];
            let mut repeats = 1;
            while index + (repeats + 1) * unit_len <= tokens.len()
                && &tokens[index + repeats * unit_len..index + (repeats + 1) * unit_len] == unit
            {
                repeats += 1;
            }
            if repeats >= min_repeats {
                best = best.max((unit_len * repeats) as f64 / tokens.len() as f64);
                index += unit_len * repeats;
            } else {
                index += 1;
            }
        }
    }
    best
}

fn repeated_char_unit_coverage(token: &str) -> f64 {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() < 3 {
        return 0.0;
    }
    let mut best: f64 = 0.0;
    for unit_len in 1..=8.min(chars.len() / 3) {
        let unit = &chars[..unit_len];
        let mut repeats = 1;
        while (repeats + 1) * unit_len <= chars.len()
            && &chars[repeats * unit_len..(repeats + 1) * unit_len] == unit
        {
            repeats += 1;
        }
        if repeats >= 3 {
            best = best.max((unit_len * repeats) as f64 / chars.len() as f64);
        }
    }
    best
}

pub fn annotation_value(
    assessment: RepetitionAssessment,
    pattern_score: f64,
    character_repetition_score: f64,
    window_seconds: u64,
    minimum_count: u64,
) -> Value {
    let character_repetition = character_repetition_score > 0.0;
    let combined_pattern_score = pattern_score.max(character_repetition_score).min(1.0);
    let pattern = character_repetition || pattern_score >= PATTERN_COVERAGE_THRESHOLD;
    json!({
        "repeated": assessment.repeated,
        "count": assessment.total_count,
        "sameUserCount": assessment.same_user_count,
        "windowSeconds": window_seconds,
        "minimumCount": minimum_count,
        "pattern": pattern,
        "patternScore": combined_pattern_score,
        "filtered": assessment.repeated || pattern,
    })
}

/// Builds the only moderation proposal TextIntel owns: repetitive chat stays
/// visible in the feed, but the host's TTS projection must go silent. The
/// host stamps and validates the proposal again before enforcing it.
pub fn repetition_tts_decision(event: &Value, enabled: bool) -> Option<EventDecision> {
    if !enabled {
        return None;
    }
    let evidence = event.pointer("/intel/providers/textintel/comment/repetitionEvidence")?;
    let repeated = evidence
        .get("repeated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pattern = evidence
        .get("pattern")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !repeated && !pattern {
        return None;
    }
    let mut reasons = Vec::new();
    if repeated {
        reasons.push("repeated-comment".to_owned());
    }
    if pattern {
        reasons.push("repetitive-pattern".to_owned());
    }
    let mut decision = EventDecision::suppress(
        DecisionActor {
            kind: "processor".to_owned(),
            id: "textintel.repetition-decision".to_owned(),
        },
        vec![DecisionTarget::Tts],
    );
    decision.reasons = reasons;
    decision.evidence_refs = vec!["event.intel.providers.textintel.comment.repetitionEvidence".to_owned()];
    decision.confidence = Some(if repeated {
        0.9
    } else {
        evidence
            .get("patternScore")
            .and_then(Value::as_f64)
            .unwrap_or(0.75)
            .clamp(0.0, 1.0)
    });
    Some(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_marks_second_repetition_not_the_first() {
        let mut tracker = RepetitionTracker::default();
        let first = tracker.observe("Hola hola", "user", 120, 2);
        assert!(!first.repeated);
        assert_eq!(first.total_count, 1);
        let second = tracker.observe(" hola   HOLA ", "other", 120, 2);
        assert!(second.repeated);
        assert_eq!(second.total_count, 2);
        assert_eq!(second.same_user_count, 1);
        let third = tracker.observe("hola hola", "user", 120, 2);
        assert_eq!(third.same_user_count, 2);
    }

    #[test]
    fn detects_repeated_word_and_compact_patterns() {
        assert!(is_repetitive_pattern("hola hola hola"));
        assert!(is_repetitive_pattern("compra ya compra ya"));
        assert!(is_repetitive_pattern("jajajaja"));
        assert!(repetitive_pattern_score("hola comunidad") < PATTERN_COVERAGE_THRESHOLD);
    }

    #[test]
    fn decision_targets_tts_only() {
        let event = json!({"intel":{"providers":{"textintel":{"comment":{"repetitionEvidence":{"repeated":true,"pattern":false,"patternScore":0.0}}}}}});
        let decision = repetition_tts_decision(&event, true).unwrap();
        assert_eq!(decision.targets, vec![DecisionTarget::Tts]);
        assert_eq!(decision.reasons, vec!["repeated-comment"]);
        assert!(repetition_tts_decision(&event, false).is_none());
    }
}
