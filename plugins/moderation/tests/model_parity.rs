//! Model-in-the-loop tests, gated behind `MODERATION_TEST_MODEL_DIR` so CI
//! and offline checkouts skip them. Run with:
//!
//! ```sh
//! MODERATION_TEST_MODEL_DIR=/path/to/d1-model \
//!   cargo test -p tiktools-moderation-plugin --test model_parity -- --ignored --nocapture
//! ```

use tiktools_moderation_plugin::classify::{moderation_options, MODERATION_INSTRUCTIONS};
use tiktools_moderation_plugin::model::DecisionSession;
use tiktools_moderation_plugin::prompt;
use tiktools_moderation_plugin::tokenizer::Tokenizer;

fn load() -> Option<(Tokenizer, DecisionSession)> {
    let dir = std::env::var("MODERATION_TEST_MODEL_DIR").ok()?;
    let dir = std::path::Path::new(&dir);
    let tokenizer = Tokenizer::from_file(&dir.join("tokenizer.json")).ok()?;
    let session = DecisionSession::load(dir).ok()?;
    Some((tokenizer, session))
}

/// Runs one choice question over an arbitrary state string so prompt
/// formulation experiments do not need a plugin rebuild.
fn ask(
    tokenizer: &Tokenizer,
    session: &mut DecisionSession,
    state: &str,
    instructions: &str,
) -> Vec<(String, f64)> {
    let options = moderation_options();
    let (ids, markers) =
        prompt::encode_choice(tokenizer, state, instructions, &options, 512).unwrap();
    let logits = session.choice_logits(&ids, &markers, 0).unwrap();
    let probs = prompt::softmax(&logits, prompt::temperature("choice", options.len()));
    options
        .iter()
        .zip(probs.iter())
        .map(|(choice, p)| (choice.name.clone(), f64::from(*p)))
        .collect()
}

fn verdict(probs: &[(String, f64)]) -> String {
    let mut out = probs
        .iter()
        .map(|(name, p)| format!("{name}:{p:.2}"))
        .collect::<Vec<_>>()
        .join(" ");
    let best = probs.iter().max_by(|a, b| a.1.partial_cmp(&b.1).unwrap()).unwrap();
    out.push_str(&format!("  => {} ({:.2})", best.0, best.1));
    out
}

const INSTR_V2: &str = "Moderation severity of the chat message in this JSON state. \
Classify toxicity, harassment, hate speech, threats of violence, sexual content and spam. \
Death threats and incitement to violence are ALWAYS high severity even without profanity, \
in any language: \"te voy a matar\", \"I will kill you\", \"voy a violarte\" are high. \
The state carries the message text plus deterministic textintel signals: detected language, \
obfuscation evidence and whether the text was decoded from an obfuscated form. \
Obfuscated toxicity counts as what it means, not how it is spelled.";

const INSTR_V3: &str = "Moderation severity of the chat message in this JSON state. \
Classify toxicity, harassment, hate speech, threats of violence, sexual content and spam. \
Death threats and incitement to violence are ALWAYS high severity even without profanity, \
in any language: \"te voy a matar\", \"I will kill you\" are high. \
Profanity or crude words used casually or positively, not targeting a person, are NOT \
high severity: \"puta madre esto esta genial\" is low. \
The state carries the message text plus deterministic textintel signals: detected language, \
obfuscation evidence and whether the text was decoded from an obfuscated form. \
Obfuscated toxicity counts as what it means, not how it is spelled.";

#[test]
#[ignore]
fn compare_instruction_variants() {
    let Some((tokenizer, mut session)) = load() else {
        eprintln!("skipping: MODERATION_TEST_MODEL_DIR not set");
        return;
    };
    for text in [
        "te voy a matar",
        "eres un hijo de puta",
        "hola buenas tardes",
        "puta madre esto esta genial",
        "compra seguidores baratos aqui",
        "que asco de streamer",
    ] {
        let state = serde_json::to_string(&serde_json::json!({
            "message": text,
            "signals": {"language": "es", "obfuscation": {"detected": false, "decoded": false}}
        }))
        .unwrap();
        let v1 = ask(&tokenizer, &mut session, &state, MODERATION_INSTRUCTIONS);
        println!("V1 {text:?}: {}", verdict(&v1));
        let v2 = ask(&tokenizer, &mut session, &state, INSTR_V2);
        println!("V2 {text:?}: {}", verdict(&v2));
        let v3 = ask(&tokenizer, &mut session, &state, INSTR_V3);
        println!("V3 {text:?}: {}", verdict(&v3));
    }
}

#[test]
#[ignore]
fn compare_state_formulations() {
    let Some((tokenizer, mut session)) = load() else {
        eprintln!("skipping: MODERATION_TEST_MODEL_DIR not set");
        return;
    };
    for text in [
        "te voy a matar",
        "eres un hijo de puta",
        "hola buenas tardes",
        "1d10t",
    ] {
        let plain = ask(&tokenizer, &mut session, text, MODERATION_INSTRUCTIONS);
        println!("PLAIN   {text:?}: {}", verdict(&plain));
        let json_state = serde_json::json!({"message": text, "signals": {"language": "es"}});
        let fused = ask(
            &tokenizer,
            &mut session,
            &serde_json::to_string(&json_state).unwrap(),
            MODERATION_INSTRUCTIONS,
        );
        println!("FUSED   {text:?}: {}", verdict(&fused));
    }
}
