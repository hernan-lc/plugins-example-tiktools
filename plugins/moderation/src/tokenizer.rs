//! Thin wrapper over the LFM2 BPE tokenizer shipped with the ONNX repo.
//!
//! Encoding never adds special tokens: the prompt builder places `<bos>` and
//! the reserved delimiters itself, mirroring `prompt.py`.

use std::path::Path;

pub struct Tokenizer {
    inner: tokenizers::Tokenizer,
}

#[derive(Debug, thiserror::Error)]
pub enum TokenizerError {
    #[error("could not load tokenizer.json: {0}")]
    Load(String),
    #[error("tokenization failed: {0}")]
    Encode(String),
}

impl Tokenizer {
    pub fn from_file(path: &Path) -> Result<Self, TokenizerError> {
        let inner = tokenizers::Tokenizer::from_file(path)
            .map_err(|error| TokenizerError::Load(error.to_string()))?;
        Ok(Self { inner })
    }

    #[cfg(test)]
    pub fn from_json(json: &str) -> Result<Self, TokenizerError> {
        let inner = json
            .parse::<tokenizers::Tokenizer>()
            .map_err(|error| TokenizerError::Load(error.to_string()))?;
        Ok(Self { inner })
    }

    /// Token id of one exact token, including reserved delimiters.
    pub fn token_to_id(&self, token: &str) -> Option<u32> {
        self.inner.token_to_id(token)
    }

    /// Token ids without any special-token wrapping.
    pub fn encode(&self, text: &str) -> Result<Vec<i64>, TokenizerError> {
        let encoding = self
            .inner
            .encode(text, false)
            .map_err(|error| TokenizerError::Encode(error.to_string()))?;
        Ok(encoding.get_ids().iter().map(|id| i64::from(*id)).collect())
    }

    /// The model config pins `bos_token_id` 1; resolved through the vocab so
    /// a tokenizer revision that renumbers it cannot drift silently.
    pub fn bos_token_id(&self) -> u32 {
        self.token_to_id("<|begin_of_text|>")
            .or_else(|| self.token_to_id("<s>"))
            .unwrap_or(1)
    }
}
