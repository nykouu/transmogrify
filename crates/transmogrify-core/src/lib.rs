//! Transmogrify core: the audio pipeline and (later) speech recognition,
//! voice backends, OSC and presets. This crate has no UI dependencies so it
//! can be tested and benchmarked headless.

pub mod audio;
pub mod chain;
pub mod classic;
pub mod cloud;
pub mod denoise;
pub mod diffsinger;
pub mod filter_profiles;
pub mod filters;
pub mod hotwords;
pub mod live;
pub mod memory;
pub mod microphone;
pub mod models;
pub mod numbers;
pub mod osc;
pub mod pipeline;
mod pipes;
pub mod presets;
pub mod qwen;
pub mod qwen_host;
pub mod reference;
pub mod rvc;
pub mod settings;
pub mod sounds;
pub mod spoken;
pub mod stt;
pub mod translate;
pub mod tts;
pub mod utau;
pub mod wav;

/// Sample rate used throughout the pipeline. PipeWire resamples at the edges.
pub const SAMPLE_RATE: u32 = 48_000;

/// Reverse-DNS application ID.
pub const APP_ID: &str = "io.github.nykouu.Transmogrify";
