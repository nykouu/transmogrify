//! Streaming speech recognition.
//!
//! The recognizer is fed microphone audio in small chunks and reports its
//! current hypothesis for the utterance in progress. When it hears a pause
//! it marks the hypothesis as final and starts a new utterance.

use std::path::Path;

use anyhow::{anyhow, Result};
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream};

use crate::models::{find_onnx, required};

/// Silence after speech that ends an utterance. Shorter means the voice
/// answers sooner but splits sentences at short pauses.
const END_SILENCE_SECS: f32 = 0.35;

/// The recognizer's current view of the utterance in progress.
#[derive(Debug, Clone, PartialEq)]
pub struct Hypothesis {
    /// Text recognized so far in this utterance.
    pub text: String,
    /// True when a pause ended the utterance; the next hypothesis starts
    /// from empty.
    pub is_final: bool,
    /// How long ago (in audio time) the last recognized word was spoken.
    pub seconds_since_last_word: f32,
}

/// A speech recognition engine that works on a live stream.
pub trait SpeechToText: Send {
    /// Feeds mono audio. Returns a hypothesis when the text changed or the
    /// utterance ended.
    fn accept(&mut self, sample_rate: u32, samples: &[f32]) -> Option<Hypothesis>;
}

/// Streaming transducer models (Zipformer and friends) run by sherpa-onnx.
pub struct SherpaStreaming {
    recognizer: OnlineRecognizer,
    stream: OnlineStream,
    last_text: String,
    /// Seconds of audio fed since the current utterance started.
    fed_secs: f64,
}

impl SherpaStreaming {
    /// Loads a streaming transducer model from `model_dir` (a folder with
    /// `encoder*.onnx`, `decoder*.onnx`, `joiner*.onnx` and `tokens.txt`).
    pub fn load(model_dir: &Path, threads: i32) -> Result<Self> {
        let mut config = OnlineRecognizerConfig::default();
        config.model_config.transducer.encoder = Some(find_onnx(model_dir, "encoder", true)?);
        config.model_config.transducer.decoder = Some(find_onnx(model_dir, "decoder", false)?);
        config.model_config.transducer.joiner = Some(find_onnx(model_dir, "joiner", true)?);
        config.model_config.tokens = Some(required(model_dir, "tokens.txt")?);
        config.model_config.num_threads = threads;
        config.decoding_method = Some("greedy_search".into());
        config.enable_endpoint = true;
        // Rule 1: silence with no speech at all. Rule 2: silence after
        // speech. Rule 3: maximum utterance length.
        config.rule1_min_trailing_silence = 2.4;
        config.rule2_min_trailing_silence = END_SILENCE_SECS;
        config.rule3_min_utterance_length = 20.0;

        let recognizer = OnlineRecognizer::create(&config)
            .ok_or_else(|| anyhow!("could not load the speech model in {}", model_dir.display()))?;
        let stream = recognizer.create_stream();
        Ok(Self {
            recognizer,
            stream,
            last_text: String::new(),
            fed_secs: 0.0,
        })
    }
}

impl SpeechToText for SherpaStreaming {
    fn accept(&mut self, sample_rate: u32, samples: &[f32]) -> Option<Hypothesis> {
        if samples.is_empty() || sample_rate == 0 {
            return None;
        }
        self.stream.accept_waveform(sample_rate as i32, samples);
        self.fed_secs += samples.len() as f64 / f64::from(sample_rate);
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }

        let result = self.recognizer.get_result(&self.stream);
        let text = result
            .as_ref()
            .map(|r| normalize(&r.text))
            .unwrap_or_default();
        let last_word_at = result
            .as_ref()
            .and_then(|r| r.timestamps.as_ref())
            .and_then(|t| t.last().copied());
        let is_final = self.recognizer.is_endpoint(&self.stream);

        let hypothesis =
            (is_final && !text.is_empty() || text != self.last_text).then(|| Hypothesis {
                text: text.clone(),
                is_final,
                seconds_since_last_word: last_word_at
                    .map(|at| (self.fed_secs as f32 - at).max(0.0))
                    .unwrap_or(0.0),
            });

        if is_final {
            self.recognizer.reset(&self.stream);
            self.last_text.clear();
            self.fed_secs = 0.0;
        } else {
            self.last_text = text;
        }
        hypothesis
    }
}

/// Models differ in letter case; present everything in lower case with
/// single spaces. (Punctuation and capitalization are a later step.)
fn normalize(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_lowercases_and_collapses_spaces() {
        assert_eq!(normalize("  HELLO   World "), "hello world");
        assert_eq!(normalize(""), "");
    }
}
