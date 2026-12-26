//! Voice backends: text in, speech out.
//!
//! Every backend implements [`VoiceBackend`], so the pipeline can swap them.
//! Qwen3-TTS runs on the graphics card, see [`crate::qwen`]. The others run
//! on the CPU through sherpa-onnx:
//!
//! - **ZipVoice** clones a voice from a few seconds of reference audio and
//!   its transcript. It sounds the most like the sample.
//! - **Pocket TTS** clones from the audio alone, but less faithfully.
//! - **Supertonic** has a set of built-in speakers and is very fast.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsPocketModelConfig,
    OfflineTtsSupertonicModelConfig, OfflineTtsZipvoiceModelConfig,
};

use crate::models::{find_onnx, required, EARLIER_ZIPVOICE, ENGLISH_LEXICON, VOCODER_MODEL};
use crate::spoken::{pronunciation_files, Dictionary};

/// A short recording of the voice to imitate.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceClip {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    /// What is said in it, once known (see [`crate::reference`]).
    pub text: Option<String>,
}

impl ReferenceClip {
    /// Reads a WAV file (any common encoding; stereo is mixed down).
    pub fn read(path: &Path) -> Result<Self> {
        let audio = crate::wav::read(path)?;
        Ok(Self {
            samples: audio.samples,
            sample_rate: audio.sample_rate,
            text: None,
        })
    }
}

/// How something was said: the recording of a phrase, at 16 kHz, and when
/// each of its words was said in it (seconds).
#[derive(Debug, Clone, PartialEq)]
pub struct Melody {
    pub audio: Vec<f32>,
    pub words: Vec<(f32, f32)>,
}

/// Per-utterance voice settings.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceParams {
    /// Speaker number for backends with built-in voices.
    pub speaker: i32,
    /// Speaking rate; 1.0 is the model's normal speed.
    pub speed: f32,
    /// Semitones higher, moved after the voice has spoken; for voices that
    /// have no pitch of their own.
    pub pitch: f32,
    /// Voice to clone, for backends that support cloning. `None` uses the
    /// backend's default voice.
    pub reference: Option<Arc<ReferenceClip>>,
    /// Refinement steps; fewer is faster and a little rougher. `None`
    /// uses the backend's normal quality.
    pub steps: Option<i32>,
    /// Use compressed weights if the model has them: about twice as fast,
    /// but rougher and less like the sample.
    pub light: bool,
    /// The voicebank, for UTAU voices.
    pub voicebank: Option<Arc<crate::utau::UtauSettings>>,
    /// How the words were said, for voices that follow it.
    pub melody: Option<Arc<Melody>>,
    /// The online voice, for [`VoiceModel::Cloud`].
    pub cloud: Option<Arc<crate::cloud::CloudVoice>>,
    /// The classic voice, for [`VoiceModel::Classic`].
    pub classic: Option<Arc<crate::classic::ClassicVoice>>,
    /// What is said is put into another language first.
    pub translate: Option<Arc<crate::translate::Translation>>,
}

impl Default for VoiceParams {
    fn default() -> Self {
        Self {
            speaker: 0,
            speed: 1.0,
            pitch: 0.0,
            reference: None,
            steps: None,
            light: false,
            voicebank: None,
            melody: None,
            cloud: None,
            classic: None,
            translate: None,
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
    /// Does what can be done before the first phrase, to speak it sooner.
    fn prepare(&mut self, _params: &VoiceParams) -> Result<()> {
        Ok(())
    }
    /// Speaks `text` and hands the sound to `sink` as soon as there is some.
    /// Now and then it gets nothing, as a chance to say stop: that ends this
    /// early once `sink` returns false.
    fn stream(
        &mut self,
        text: &str,
        params: &VoiceParams,
        sink: &mut dyn FnMut(&[f32]) -> bool,
    ) -> Result<()> {
        sink(&self.synthesize(text, params)?);
        Ok(())
    }
}

/// The voice models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VoiceModel {
    /// ZipVoice: the most faithful voice cloning.
    Zip,
    /// Kyutai Pocket TTS: voice cloning on the CPU.
    Pocket,
    /// Supertonic: built-in speakers, fastest.
    Supertonic,
    /// Qwen3-TTS: the most natural voice cloning. Needs a graphics card.
    Qwen,
    /// A UTAU voicebank, which sings what was said. Not offered as a
    /// default voice: each needs its own bank.
    Utau,
    /// A voice of an online service (see [`crate::cloud`]).
    Cloud,
    /// A classic formant voice (see [`crate::classic`]).
    Classic,
}

impl VoiceModel {
    pub const ALL: [VoiceModel; 4] = [
        VoiceModel::Zip,
        VoiceModel::Pocket,
        VoiceModel::Supertonic,
        VoiceModel::Qwen,
    ];

    /// Name of the model's folder (or file) inside the models folder.
    pub fn folder(self) -> &'static str {
        match self {
            VoiceModel::Zip => "sherpa-onnx-zipvoice-distill-zh-en-emilia",
            VoiceModel::Pocket => "sherpa-onnx-pocket-tts-int8-2026-01-26",
            VoiceModel::Supertonic => "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
            VoiceModel::Qwen => crate::qwen::TALKER,
            // Only the dictionary.
            VoiceModel::Utau | VoiceModel::Cloud | VoiceModel::Classic => ".",
        }
    }

    /// Files it needs besides its own folder, inside the models folder.
    pub fn extra_files(self) -> &'static [&'static str] {
        match self {
            VoiceModel::Zip => &[VOCODER_MODEL, ENGLISH_LEXICON],
            VoiceModel::Qwen => &[crate::qwen::CODEC],
            VoiceModel::Utau => &[ENGLISH_LEXICON],
            VoiceModel::Pocket
            | VoiceModel::Supertonic
            | VoiceModel::Cloud
            | VoiceModel::Classic => &[],
        }
    }

    /// True if it clones and needs the sample's transcript to do so.
    pub fn needs_transcript(self) -> bool {
        matches!(self, VoiceModel::Zip | VoiceModel::Qwen)
    }

    /// Short identifier used on the command line and in settings.
    pub fn id(self) -> &'static str {
        match self {
            VoiceModel::Zip => "zipvoice",
            VoiceModel::Pocket => "pocket",
            VoiceModel::Supertonic => "supertonic",
            VoiceModel::Qwen => "qwen",
            VoiceModel::Utau => "utau",
            VoiceModel::Cloud => "cloud",
            VoiceModel::Classic => "classic",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|model| model.id() == id)
    }

    /// Loads the model from the models folder.
    /// `light` picks compressed weights where there is a choice.
    pub fn load(
        self,
        models_root: &Path,
        threads: i32,
        light: bool,
    ) -> Result<Box<dyn VoiceBackend>> {
        let dir = &models_root.join(self.folder());
        Ok(match self {
            VoiceModel::Zip => Box::new(SherpaVoice::zipvoice(dir, models_root, threads, light)?),
            VoiceModel::Pocket => Box::new(SherpaVoice::pocket(dir, threads)?),
            VoiceModel::Supertonic => Box::new(SherpaVoice::supertonic(dir, threads)?),
            VoiceModel::Qwen => Box::new(crate::qwen_host::RemoteQwen::load(models_root)?),
            VoiceModel::Utau => Box::new(crate::utau::UtauVoice::load(
                models_root,
                &models_root.join(ENGLISH_LEXICON),
            )?),
            VoiceModel::Cloud => Box::new(crate::cloud::CloudBackend::default()),
            VoiceModel::Classic => Box::new(crate::classic::ClassicBackend::default()),
        })
    }
}

/// A voice model run in-process by sherpa-onnx.
pub struct SherpaVoice {
    tts: OfflineTts,
    model: VoiceModel,
    /// Voice used when the caller gives no reference (Pocket).
    default_reference: Option<Arc<ReferenceClip>>,
    /// Words the model can pronounce (ZipVoice).
    dictionary: Option<Dictionary>,
}

/// The voice imitated when the user has not picked one.
pub fn default_reference(models_root: &Path) -> Result<ReferenceClip> {
    ReferenceClip::read(
        &models_root
            .join(VoiceModel::Pocket.folder())
            .join("test_wavs/bria.wav"),
    )
}

impl SherpaVoice {
    fn zipvoice(dir: &Path, models_root: &Path, threads: i32, light: bool) -> Result<Self> {
        let earlier = models_root.join(EARLIER_ZIPVOICE);
        let (dir, encoder, decoder) = if !dir.is_dir() {
            (earlier.as_path(), "encoder.int8.onnx", "decoder.int8.onnx")
        } else if light {
            (dir, "text_encoder_int8.onnx", "fm_decoder_int8.onnx")
        } else {
            (dir, "text_encoder.onnx", "fm_decoder.onnx")
        };
        let files = pronunciation_files(
            models_root,
            Path::new(&required(models_root, ENGLISH_LEXICON)?),
            Path::new(&required(dir, "tokens.txt")?),
        )?;
        let mut config = OfflineTtsConfig::default();
        config.model.zipvoice = OfflineTtsZipvoiceModelConfig {
            tokens: Some(files.tokens.to_string_lossy().into_owned()),
            encoder: Some(required(dir, encoder)?),
            decoder: Some(required(dir, decoder)?),
            vocoder: Some(required(models_root, VOCODER_MODEL)?),
            lexicon: Some(files.lexicon.to_string_lossy().into_owned()),
            data_dir: None,
            feat_scale: 0.1,
            t_shift: 0.5,
            target_rms: 0.1,
            guidance_scale: 1.0,
        };
        config.model.num_threads = threads;
        let tts = create(&config, dir)?;
        Ok(Self {
            tts,
            model: VoiceModel::Zip,
            default_reference: None,
            dictionary: Some(Dictionary::read(&files.lexicon)?),
        })
    }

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
            dictionary: None,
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
            dictionary: None,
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
            cloning: self.model != VoiceModel::Supertonic,
            speakers: match self.model {
                VoiceModel::Zip
                | VoiceModel::Pocket
                | VoiceModel::Qwen
                | VoiceModel::Utau
                | VoiceModel::Cloud
                | VoiceModel::Classic => 0,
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
        let mut text = std::borrow::Cow::Borrowed(text);
        match self.model {
            VoiceModel::Zip => {
                let reference = params
                    .reference
                    .as_ref()
                    .ok_or_else(|| anyhow!("this voice needs a voice sample"))?;
                let transcript = reference
                    .text
                    .as_ref()
                    .ok_or_else(|| anyhow!("the voice sample has no transcript"))?;
                let transcript = &**transcript;
                let respell = |text: &str| match &self.dictionary {
                    Some(dictionary) => dictionary.respell(text),
                    None => text.to_string(),
                };
                config.reference_audio = Some(reference.samples.clone());
                config.reference_sample_rate = reference.sample_rate as i32;
                // The model is distilled for four steps; more does not
                // bring the voice closer to the sample.
                config.num_steps = params.steps.unwrap_or(4).clamp(2, 16);
                let transcript = respell(transcript);
                text = respell(&text).into();
                if let Some(dictionary) = &self.dictionary {
                    config.speed = engine_speed(
                        config.speed,
                        reference.samples.len() as f32 / reference.sample_rate.max(1) as f32,
                        dictionary.sounds(&transcript),
                        dictionary.sounds(&text),
                    );
                }
                config.reference_text = Some(transcript);
            }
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
            VoiceModel::Qwen | VoiceModel::Utau | VoiceModel::Cloud | VoiceModel::Classic => {
                unreachable!("has a backend of its own")
            }
        }
        config.extra = Some(extra);

        let audio = self
            .tts
            .generate_with_config(&text, &config, None::<fn(&[f32], f32) -> bool>)
            .ok_or_else(|| anyhow!("the voice model produced no audio"))?;
        let mut samples = audio.samples().to_vec();
        level(&mut samples, self.sample_rate());
        Ok(samples)
    }
}

/// ZipVoice's engine divides the length of the sample *and* the new speech
/// by the speed, then cuts the sample off again, so a speed of 1.1 can come
/// out as 1.5. This returns the value that gives the wanted speed.
fn engine_speed(wanted: f32, sample_secs: f32, sample_sounds: usize, new_sounds: usize) -> f32 {
    if (wanted - 1.0).abs() < 0.01 || sample_sounds == 0 || new_sounds == 0 {
        return 1.0;
    }
    // How the engine estimates the length of the new speech.
    let new_secs = sample_secs * new_sounds as f32 / sample_sounds as f32;
    (sample_secs + new_secs) / (sample_secs + new_secs / wanted)
}

/// Loudness every phrase is brought to (RMS of its louder half).
pub(crate) const TARGET_RMS: f32 = 0.12;
const PEAK_LIMIT: f32 = 0.95;

/// Gives every phrase and every voice the same loudness, without clipping.
pub(crate) fn level(samples: &mut [f32], sample_rate: u32) {
    let rms = loudness(samples, sample_rate);
    if rms >= 1e-4 {
        amplify(samples, (TARGET_RMS / rms).min(8.0));
    }
}

/// RMS of the louder half, so that pauses do not count.
pub(crate) fn loudness(samples: &[f32], sample_rate: u32) -> f32 {
    let frame = (sample_rate as usize / 50).max(1);
    let mut powers: Vec<f32> = samples
        .chunks(frame)
        .map(|chunk| chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32)
        .collect();
    powers.sort_by(|a, b| b.total_cmp(a));
    powers.truncate(powers.len().div_ceil(2));
    (powers.iter().sum::<f32>() / powers.len().max(1) as f32).sqrt()
}

/// Multiplies by `gain` without clipping.
pub(crate) fn amplify(samples: &mut [f32], gain: f32) {
    for sample in samples {
        // Straight up to 0.7, then rounded off towards the limit.
        let value = *sample * gain;
        let over = value.abs() - 0.7;
        *sample = if over > 0.0 {
            let room = PEAK_LIMIT - 0.7;
            value.signum() * (0.7 + room * (over / room).tanh())
        } else {
            value
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_corrected_for_the_sample() {
        assert_eq!(engine_speed(1.0, 8.0, 80, 20), 1.0);
        // 8 s of sample, 2 s of speech, wanted twice as fast: 1 s.
        let speed = engine_speed(2.0, 8.0, 80, 20);
        assert!((10.0 / speed - 8.0 - 1.0).abs() < 1e-4);
        assert_eq!(engine_speed(1.5, 8.0, 0, 20), 1.0);
    }

    #[test]
    fn phrases_end_up_equally_loud_and_never_clip() {
        let tone = |peak: f32| -> Vec<f32> {
            (0..24_000)
                .map(|i| peak * (i as f32 * 0.05).sin())
                .collect()
        };
        let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
        for peak in [0.03, 0.3, 1.4] {
            let mut samples = tone(peak);
            level(&mut samples, 24_000);
            assert!((rms(&samples) - TARGET_RMS).abs() < 0.02);
        }
        let mut spiky = tone(0.05);
        spiky[5_000] = 1.0;
        level(&mut spiky, 24_000);
        assert!(spiky.iter().all(|s| s.abs() <= PEAK_LIMIT));
        let mut silence = vec![0.0; 100];
        level(&mut silence, 24_000);
        assert_eq!(silence, vec![0.0; 100]);
    }
}

#[cfg(test)]
mod saying {
    use super::*;

    /// Says each word in `SAY_WORDS` (separated by `,`) with ZipVoice in a
    /// sentence, and prints what speech recognition hears, to compare
    /// pronunciations. Models are in `TRANSMOGRIFY_MODELS`.
    #[test]
    #[ignore]
    fn zipvoice_says_words() {
        let models = std::path::PathBuf::from(std::env::var("TRANSMOGRIFY_MODELS").unwrap());
        let transcriber = crate::stt::Transcriber::load(&models, 2).unwrap();
        let mut reference = default_reference(&models).unwrap();
        let heard = transcriber.transcribe(&crate::utau::bank::resample(
            &reference.samples,
            reference.sample_rate,
            16_000,
        ));
        reference.text = Some(heard);
        let mut voice = VoiceModel::Zip.load(&models, 2, false).unwrap();
        let params = VoiceParams {
            reference: Some(Arc::new(reference)),
            ..VoiceParams::default()
        };
        for word in std::env::var("SAY_WORDS").unwrap().split(',') {
            let audio = voice
                .synthesize(&format!("Now say {word} again."), &params)
                .unwrap();
            let heard = transcriber.transcribe(&crate::utau::bank::resample(
                &audio,
                voice.sample_rate(),
                16_000,
            ));
            println!("SAID {word}\t{heard}");
        }
    }
}
