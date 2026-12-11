//! Inference: local llama-server engine, per-session reasoning effort and
//! generation-settings resolution.
pub mod diagnostics;
pub mod effort;
pub mod engine;
pub mod engine_diagnosis;
pub mod engines;
pub mod fit;
pub mod generation;
pub mod gguf;
pub mod anthropic;
pub mod providers;
pub mod vision;

pub use effort::Effort;
