//! Chat moderation severity classifier plugin.
//!
//! The plugin classifies every chat comment into a `low` / `medium` / `high`
//! moderation severity with the d1-omni-600M decision model (one forward
//! pass, no generated tokens) after preprocessing the text with the
//! textintel crate, so obfuscated insults (`1d10t`, confusable lookalikes)
//! reach the classifier in their intended reading.
//!
//! - [`prompt`] — d1 question encoding ported from the model's `prompt.py`.
//! - [`tokenizer`] — the LFM2 BPE tokenizer wrapper.
//! - [`model`] — trusted-size/sha256 download management plus the ONNX session.
//! - [`classify`] — the analyze pipeline tying preprocessing to inference.
//! - [`decision`] — the decision-stage suppression proposal.
//! - [`settings`] — lenient per-field settings parsing.
//! - [`warmup`] — single-flight background loading for the classifier.

pub mod classify;
pub mod decision;
pub mod model;
pub mod prompt;
pub mod settings;
pub mod tokenizer;
pub mod warmup;

pub use classify::{moderation_annotation, ModerationClassifier, ModerationEvidence};
pub use decision::moderation_decision;
pub use settings::ModerationSettings;
pub use warmup::{BackgroundLoader, LoaderSnapshot};
