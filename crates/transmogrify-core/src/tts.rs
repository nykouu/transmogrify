//! Voice backends: text in, speech out.
//!
//! Every backend implements [`VoiceBackend`], so the pipeline (and later
//! the settings) can swap them. Two run in-process on the CPU through
//! sherpa-onnx:
//!
//! - **Pocket TTS** clones a voice from a few seconds of reference audio.
//! - **Supertonic** has a set of built-in speakers and is very fast.
//!
//! The Qwen3-TTS sidecar will be a third implementation.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsPocketModelConfig,
    OfflineTtsSupertonicModelConfig,
};

use crate::models::{find_onnx, required};

/// A short recording of the voice to imitate.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceClip {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl ReferenceClip {
    /// Reads a WAV file (any common encoding; stereo is mixed down).
    pub fn read(path: &Path) -> Result<Self> {
        let audio = crate::wav::read(path)?;
        Ok(Self {
            samples: audio.samples,
            sample_rate: audio.sample_rate,
        })
    }
}

/// Per-utterance voice settings.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceParams {
    /// Speaker number for backends with built-in voices.
    pub speaker: i32,
    /// Speaking rate; 1.0 is the model's normal speed.
    pub speed: f32,
    /// Voice to clone, for backends that support cloning. `None` uses the
    /// backend's default voice.
    pub reference: Option<Arc<ReferenceClip>>,
    /// Refinement steps; fewer is faster and a little rougher. `None`
    /// uses the backend's normal quality.
    pub steps: Option<i32>,
}

impl Default for VoiceParams {
    fn default() -> Self {
        Self {
            speaker: 0,
            speed: 1.0,
            reference: None,
            steps: None,
        }
    }
}

/// What a backend can do, so the UI can hide controls that do not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceCaps {
    /// Can imitate a voice from a [`ReferenceClip`].
    pub cloning: bool,
    /// Number of built-in speakers (0 if the backend only clones).
    pub speakers: i32,
}

/// A text-to-speech engine.
pub trait VoiceBackend: Send {
    /// Sample rate of the audio this backend produces.
    fn sample_rate(&self) -> u32;
    fn capabilities(&self) -> VoiceCaps;
    /// Speaks `text` and returns mono samples at [`Self::sample_rate`].
    fn synthesize(&mut self, text: &str, params: &VoiceParams) -> Result<Vec<f32>>;
}

/// The in-process voice models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VoiceModel {
    /// Kyutai Pocket TTS: voice cloning on the CPU.
    Pocket,
    /// Supertonic: built-in speakers, fastest.
    Supertonic,
}

impl VoiceModel {
    pub const ALL: [VoiceModel; 2] = [VoiceModel::Pocket, VoiceModel::Supertonic];

    /// Name of the model's folder inside the models folder.
    pub fn folder(self) -> &'static str {
        match self {
            VoiceModel::Pocket => "sherpa-onnx-pocket-tts-int8-2026-01-26",
            VoiceModel::Supertonic => "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
        }
    }

    /// Short identifier used on the command line and in settings.
    pub fn id(self) -> &'static str {
        match self {
            VoiceModel::Pocket => "pocket",
            VoiceModel::Supertonic => "supertonic",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|model| model.id() == id)
    }

    /// Loads the model from `dir` (its own folder).
    pub fn load(self, dir: &Path, threads: i32) -> Result<SherpaVoice> {
        match self {
            VoiceModel::Pocket => SherpaVoice::pocket(dir, threads),
            VoiceModel::Supertonic => SherpaVoice::supertonic(dir, threads),
        }
    }
}

/// A voice model run in-process by sherpa-onnx.
pub struct SherpaVoice {
    tts: OfflineTts,
    model: VoiceModel,
    /// Voice used when the caller gives no reference (cloning models).
    default_reference: Option<Arc<ReferenceClip>>,
}

impl SherpaVoice {
    fn pocket(dir: &Path, threads: i32) -> Result<Self> {
        let mut config = OfflineTtsConfig::default();
        config.model.pocket = OfflineTtsPocketModelConfig {
            lm_flow: Some(find_onnx(dir, "lm_flow", true)?),
            lm_main: Some(find_onnx(dir, "lm_main", true)?),
            encoder: Some(find_onnx(dir, "encoder", true)?),
            decoder: Some(find_onnx(dir, "decoder", true)?),
            text_conditioner: Some(find_onnx(dir, "text_conditioner", true)?),
            vocab_json: Some(required(dir, "vocab.json")?),
            token_scores_json: Some(required(dir, "token_scores.json")?),
            voice_embedding_cache_capacity: 16,
        };
        config.model.num_threads = threads;
        let tts = create(&config, dir)?;
        // The model ships a sample voice; use it until the user picks one.
        let default_reference = ReferenceClip::read(&dir.join("test_wavs/bria.wav"))
            .ok()
            .map(Arc::new);
        Ok(Self {
            tts,
            model: VoiceModel::Pocket,
            default_reference,
        })
    }

    fn supertonic(dir: &Path, threads: i32) -> Result<Self> {
        let mut config = OfflineTtsConfig::default();
        config.model.supertonic = OfflineTtsSupertonicModelConfig {
            duration_predictor: Some(find_onnx(dir, "duration_predictor", true)?),
            text_encoder: Some(find_onnx(dir, "text_encoder", true)?),
            vector_estimator: Some(find_onnx(dir, "vector_estimator", true)?),
            vocoder: Some(find_onnx(dir, "vocoder", true)?),
            tts_json: Some(required(dir, "tts.json")?),
            unicode_indexer: Some(required(dir, "unicode_indexer.bin")?),
            voice_style: Some(required(dir, "voice.bin")?),
        };
        config.model.num_threads = threads;
        let tts = create(&config, dir)?;
        Ok(Self {
            tts,
            model: VoiceModel::Supertonic,
            default_reference: None,
        })
    }
}

fn create(config: &OfflineTtsConfig, dir: &Path) -> Result<OfflineTts> {
    OfflineTts::create(config)
        .ok_or_else(|| anyhow!("could not load the voice model in {}", dir.display()))
}

impl VoiceBackend for SherpaVoice {
    fn sample_rate(&self) -> u32 {
        self.tts.sample_rate().max(0) as u32
    }

    fn capabilities(&self) -> VoiceCaps {
        VoiceCaps {
            cloning: self.model == VoiceModel::Pocket,
            speakers: match self.model {
                VoiceModel::Pocket => 0,
                VoiceModel::Supertonic => self.tts.num_speakers(),
            },
        }
    }

    fn synthesize(&mut self, text: &str, params: &VoiceParams) -> Result<Vec<f32>> {
        let mut config = GenerationConfig {
            speed: params.speed.clamp(0.5, 2.0),
            ..GenerationConfig::default()
        };
        let mut extra = HashMap::new();
        match self.model {
            VoiceModel::Pocket => {
                let reference = params
                    .reference
                    .as_ref()
                    .or(self.default_reference.as_ref())
                    .ok_or_else(|| anyhow!("this voice needs a voice sample"))?;
                config.reference_audio = Some(reference.samples.clone());
                config.reference_sample_rate = reference.sample_rate as i32;
                extra.insert(
                    "max_reference_audio_len".to_string(),
                    serde_json::json!(10.0),
                );
                // A fixed seed keeps the voice the same from phrase to phrase.
                extra.insert("seed".to_string(), serde_json::json!(42));
                if let Some(steps) = params.steps {
                    config.num_steps = steps.clamp(1, 16);
                }
            }
            VoiceModel::Supertonic => {
                let speakers = self.tts.num_speakers().max(1);
                config.sid = params.speaker.clamp(0, speakers - 1);
                config.num_steps = params.steps.unwrap_or(8).clamp(2, 16);
                extra.insert("lang".to_string(), serde_json::json!("en"));
            }
        }
        config.extra = Some(extra);

        let audio = self
            .tts
            .generate_with_config(text, &config, None::<fn(&[f32], f32) -> bool>)
            .ok_or_else(|| anyhow!("the voice model produced no audio"))?;
        Ok(audio.samples().to_vec())
    }
}
