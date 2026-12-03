//! d1-omni decision prompt construction, ported from the model repo's
//! `prompt.py` (LiquidAI/d1-omni-600M). A question renders as:
//!
//! `<bos> <state> state <q> instructions <opt> <mask> option_0 </opt> ... <decide>`
//!
//! and the trunk scores the hidden state at every `<mask>` position.

use crate::tokenizer::Tokenizer;

pub const QTYPES: [(&str, i64); 3] = [("choice", 0), ("score", 1), ("noul", 2)];
pub const DELIM_STATE: &str = "<|reserved_7|>";
pub const DELIM_Q: &str = "<|reserved_8|>";
pub const DELIM_OPT: &str = "<|reserved_9|>";
pub const DELIM_OPT_END: &str = "<|reserved_10|>";
pub const DELIM_DECIDE: &str = "<|reserved_11|>";
pub const MARKER: &str = "<|mask|>";

/// Temperatures from the ONNX repo config.json; applied as logits / T before
/// softmax for text questions (audio questions carry no temperature).
pub fn temperature(qtype: &str, options: usize) -> f32 {
    let band = if options <= 2 {
        "2"
    } else if options <= 5 {
        "3-5"
    } else if options <= 10 {
        "6-10"
    } else {
        "11+"
    };
    match (qtype, band) {
        ("choice", "2") => 1.746_514_6,
        ("choice", "3-5") => 1.399_898_2,
        ("choice", "6-10") => 1.175_107_1,
        ("choice", "11+") => 1.372_515_1,
        ("noul", "2") => 1.666_322_4,
        ("score", "3-5") => 1.730_113_3,
        _ => 1.0,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub name: String,
    pub description: String,
}

/// `<|name|>` in caller text is rewritten so a state can never forge a
/// delimiter or marker token.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<|") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("|>") {
            Some(end) if after[..end].chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !after[..end].is_empty() =>
            {
                out.push_str("<\u{a6}");
                out.push_str(&after[..end]);
                out.push_str("\u{a6}>");
                rest = &after[end + 2..];
            }
            _ => {
                out.push_str("<|");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Token ids of one choice question over one state, plus the position of
/// each option's marker. Options render as `name: description` (or bare
/// `name` when the description is empty); the option block budget follows
/// the reference implementation: max(96, min(24k + 32, max_len / 2)) shared
/// out evenly, the state truncated on the right to the room left.
pub fn encode_choice(
    tok: &Tokenizer,
    state: &str,
    instructions: &str,
    options: &[Choice],
    max_len: usize,
) -> Result<(Vec<i64>, Vec<i64>), String> {
    if options.len() < 2 {
        return Err("a choice needs at least two options".to_owned());
    }
    let id_of = |token: &str| {
        tok.token_to_id(token)
            .ok_or_else(|| format!("missing delimiter token {token}"))
    };
    let opts: Vec<String> = options
        .iter()
        .map(|o| {
            if o.description.is_empty() {
                o.name.clone()
            } else {
                format!("{}: {}", o.name, o.description)
            }
        })
        .collect();
    let budget = (opts.len() * 24 + 32).min(max_len / 2).max(96);
    let per = (budget.saturating_sub(3 * opts.len()) / opts.len().max(1)).max(2);
    let mut question = vec![id_of(DELIM_Q)? as i64];
    question.extend(tok.encode(&escape(instructions)).map_err(|e| e.to_string())?);
    question.truncate(budget.max(16));
    let mut markers = Vec::with_capacity(opts.len());
    for text in &opts {
        markers.push(question.len() as i64 + 1);
        question.push(id_of(DELIM_OPT)? as i64);
        question.push(id_of(MARKER)? as i64);
        let mut opt_ids = tok.encode(&escape(&format!(" {text}"))).map_err(|e| e.to_string())?;
        opt_ids.truncate(per);
        question.extend(opt_ids);
        question.push(id_of(DELIM_OPT_END)? as i64);
    }
    question.push(id_of(DELIM_DECIDE)? as i64);
    let room = max_len.saturating_sub(question.len() + 2);
    let mut ids = vec![tok.bos_token_id() as i64, id_of(DELIM_STATE)? as i64];
    let mut state_ids = tok.encode(&escape(state)).map_err(|e| e.to_string())?;
    state_ids.truncate(room);
    let state_len = state_ids.len();
    ids.extend(state_ids);
    ids.extend(question);
    ids.truncate(max_len);
    for marker in &mut markers {
        // bos + the state delimiter + the state tokens precede the question
        // block in the final sequence.
        *marker += 2 + state_len as i64;
    }
    if markers.last().copied().unwrap_or(0) >= max_len as i64 {
        return Err("the options do not fit in the context".to_owned());
    }
    Ok((ids, markers))
}

pub fn softmax(logits: &[f32], temp: f32) -> Vec<f32> {
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let exps: Vec<f32> = logits.iter().map(|z| ((z - max) / temp).exp()).collect();
    let sum: f32 = exps.iter().sum();
    exps.iter().map(|e| e / sum).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_rewrites_special_tokens_only() {
        assert_eq!(escape("hola <|mask|> x"), "hola <\u{a6}mask\u{a6}> x");
        assert_eq!(escape("plain <| text"), "plain <| text");
        assert_eq!(escape("a <||> b"), "a <||> b");
    }

    #[test]
    fn temperature_matches_config_bands() {
        assert!((temperature("choice", 3) - 1.399_898_2).abs() < 1e-5);
        assert!((temperature("choice", 2) - 1.746_514_6).abs() < 1e-5);
        assert_eq!(temperature("score", 8), 1.0);
    }

    #[test]
    fn softmax_sums_to_one() {
        let p = softmax(&[1.0, 2.0, 3.0], 1.4);
        assert!((p.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert!(p[2] > p[1] && p[1] > p[0]);
    }
}
