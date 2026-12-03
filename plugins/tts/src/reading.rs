//! Chat-aware reading resolution: before a text reaches speech normalization,
//! the textintel fingerprint normalization rewrites obfuscated chat spellings
//! to their intended reading, so `eres un 1d10t` is spoken as `eres un idiot`
//! instead of spelled out. The fingerprint normalization is conservative with
//! ordinary text, which passes through unchanged.

use std::sync::OnceLock;

use textintel::TextIntelligence;

fn engine() -> &'static TextIntelligence {
    static ENGINE: OnceLock<TextIntelligence> = OnceLock::new();
    ENGINE.get_or_init(|| {
        TextIntelligence::production_local().unwrap_or_else(|_| TextIntelligence::default())
    })
}

/// Returns the best reading of a chat text for speech synthesis: the
/// fingerprint-normalized form when it differs from the input, or the input
/// unchanged. The same normalization backs the moderation plugin's input, so
/// both plugins read chat consistently.
/// Chat obfuscation leaves a signature the normalization is meant for:
/// tokens mixing letters and digits (`1d10t`, `imbec1l`, `salU2`). Ordinary
/// text — including legitimate numbers, which speech normalization verbalizes
/// far better — never produces this shape, so the decode only runs when the
/// signature is present.
fn looks_obfuscated(text: &str) -> bool {
    text.split_whitespace().any(|token| {
        token.chars().any(|c| c.is_ascii_alphabetic())
            && token.chars().any(|c| c.is_ascii_digit())
    })
}

pub fn chat_reading(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || !looks_obfuscated(trimmed) {
        return text.to_owned();
    }
    let Ok(fingerprint) = engine().analyze(trimmed) else {
        return text.to_owned();
    };
    match fingerprint.normalized {
        Some(normalized) if !normalized.trim().is_empty() => normalized,
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::chat_reading;

    #[test]
    fn decodes_leet_in_sentence() {
        assert_eq!(chat_reading("eres un 1d10t"), "eres un idiot");
    }

    #[test]
    fn decodes_bare_leet_token() {
        assert_eq!(chat_reading("1d10t"), "idiot");
    }

    #[test]
    fn ordinary_text_passes_through() {
        for text in [
            "hola buenas tardes",
            "gracias por el follow",
            "jajaja muy bueno",
            "que grande eres",
            "hello everyone welcome",
        ] {
            assert_eq!(chat_reading(text), text, "mangled ordinary text {text:?}");
        }
    }

    #[test]
    fn legitimate_numbers_pass_through_for_verbalization() {
        // Numbers must survive untouched so speech normalization can
        // verbalize them: the decode path would mangle `12` into leet.
        for text in ["tengo 12 libros", "son las 8 y media", "100 subs gracias"] {
            assert_eq!(chat_reading(text), text, "mangled numeric text {text:?}");
        }
    }

    #[test]
    fn empty_text_passes_through() {
        assert_eq!(chat_reading(""), "");
        assert_eq!(chat_reading("   "), "   ");
    }
}
