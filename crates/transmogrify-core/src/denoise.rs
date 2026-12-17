//! Noise suppression for the microphone.
//!
//! Two stages, both streaming at [`SAMPLE_RATE`]:
//!
//! 1. A neural denoiser (DPDFNet) removes everything that is not speech:
//!    fans, keyboards, hum, traffic.
//! 2. A level gate ([`VoiceGate`], Strong only) removes speech that is much
//!    quieter than the user: a television, or people further away. A
//!    denoiser keeps those, because they are speech too.

use std::path::Path;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sherpa_onnx::{OnlineSpeechDenoiser, OnlineSpeechDenoiserConfig};

use crate::models::DENOISER_MODEL;
use crate::SAMPLE_RATE;

/// How much of the background is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoiseSuppression {
    /// The microphone as it is.
    Off,
    /// Removes noise, keeps every voice.
    Normal,
    /// Also removes voices much quieter than the user's.
    #[default]
    Strong,
}

/// Cleans microphone audio chunk by chunk.
pub struct Cleaner {
    denoiser: Option<OnlineSpeechDenoiser>,
    gate: Option<VoiceGate>,
}

impl Cleaner {
    /// `models_root` is the models folder. Fails if the denoiser is not
    /// installed or does not load.
    pub fn load(models_root: &Path, level: NoiseSuppression) -> Result<Self> {
        if level == NoiseSuppression::Off {
            return Ok(Self::off());
        }
        let path = models_root.join(DENOISER_MODEL);
        if !path.is_file() {
            return Err(anyhow!("denoiser not installed: {}", path.display()));
        }
        let mut config = OnlineSpeechDenoiserConfig::default();
        config.model.dpdfnet.model = Some(path.to_string_lossy().into_owned());
        config.model.num_threads = 1;
        let denoiser = OnlineSpeechDenoiser::create(&config)
            .ok_or_else(|| anyhow!("could not load {}", path.display()))?;
        if denoiser.sample_rate() != SAMPLE_RATE as i32 {
            return Err(anyhow!("the denoiser has an unexpected sample rate"));
        }
        Ok(Self {
            denoiser: Some(denoiser),
            gate: (level == NoiseSuppression::Strong).then(VoiceGate::default),
        })
    }

    /// Leaves the audio untouched.
    pub fn off() -> Self {
        Self {
            denoiser: None,
            gate: None,
        }
    }

    /// Switches between [`NoiseSuppression::Normal`] and
    /// [`NoiseSuppression::Strong`]. `depth` is how far below the user's
    /// level (dB) other voices are removed.
    pub fn set_level(&mut self, level: NoiseSuppression, depth: f32) {
        if level == NoiseSuppression::Strong {
            self.gate.get_or_insert_default().depth = depth;
        } else {
            self.gate = None;
        }
    }

    /// Returns the cleaned audio that is ready. It lags the input by a few
    /// tens of milliseconds, so lengths differ from call to call.
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        let Some(denoiser) = &self.denoiser else {
            return samples.to_vec();
        };
        if samples.is_empty() {
            return Vec::new();
        }
        let cleaned = denoiser.run(samples, SAMPLE_RATE as i32).samples;
        match &mut self.gate {
            Some(gate) => gate.process(&cleaned),
            None => cleaned,
        }
    }
}

/// 10 ms.
const FRAME: usize = SAMPLE_RATE as usize / 100;
/// Normally, sound this far below the user's usual level (dB) is not the user.
const GATE_DEPTH_DB: f32 = 15.0;
/// Frames the gate stays open after the last loud one, so quiet word
/// endings survive (300 ms).
const HOLD_FRAMES: u32 = 30;
/// Frames of delay that let the gate open before the sound that opened it.
const LOOKAHEAD_FRAMES: usize = 4;
/// Speech needed to learn the user's level (4 s).
const LEARNING_FRAMES: u32 = 400;
/// The gate never demands more than this, and never less (dBFS).
const LEVEL_RANGE: (f32, f32) = (-48.0, -18.0);
/// Level assumed until the user has spoken (dBFS).
const INITIAL_LEVEL: f32 = -38.0;

/// Lets through only sound near the user's own speaking level, which it
/// learns while they talk.
pub struct VoiceGate {
    /// See [`GATE_DEPTH_DB`].
    depth: f32,
    /// The user's usual level in dBFS.
    level: f32,
    /// Level of recent sound, falling slowly (dBFS).
    envelope: f32,
    hold: u32,
    /// Frames of speech left before the level counts as learned.
    learning: u32,
    gain: f32,
    /// Audio not yet handed out: the look-ahead plus an incomplete frame.
    pending: Vec<f32>,
    /// Start of the first frame in `pending` that was not measured yet.
    measured: usize,
}

impl Default for VoiceGate {
    fn default() -> Self {
        Self {
            depth: GATE_DEPTH_DB,
            level: INITIAL_LEVEL,
            envelope: -100.0,
            hold: 0,
            learning: LEARNING_FRAMES,
            gain: 0.0,
            pending: Vec::new(),
            measured: 0,
        }
    }
}

impl VoiceGate {
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::with_capacity(samples.len() + FRAME);
        let mut consumed = 0;
        while self.pending.len() - self.measured >= FRAME {
            let open = self.measure();
            self.measured += FRAME;
            // Hand out the frame that is LOOKAHEAD_FRAMES older.
            if self.measured - consumed > LOOKAHEAD_FRAMES * FRAME {
                // Open within 5 ms, close within 60 ms: no clicks.
                let step = if open {
                    1.0 / (FRAME as f32 * 0.5)
                } else {
                    -1.0 / (FRAME as f32 * 6.0)
                };
                for sample in &self.pending[consumed..consumed + FRAME] {
                    self.gain = (self.gain + step).clamp(0.0, 1.0);
                    out.push(sample * self.gain);
                }
                consumed += FRAME;
            }
        }
        self.pending.drain(..consumed);
        self.measured -= consumed;
        out
    }

    /// Measures the next frame and decides whether the gate is open.
    fn measure(&mut self) -> bool {
        let frame = &self.pending[self.measured..self.measured + FRAME];
        let power = frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32;
        let db = 10.0 * (power + 1e-10).log10();
        self.envelope = db.max(self.envelope - 0.6);

        if db > self.level - self.depth {
            self.hold = HOLD_FRAMES;
            // Follow the user: up over about a second, down over several,
            // so one shout does not shut out normal speech. Faster at first,
            // when the level is only a guess.
            let rate = if self.learning > 0 {
                self.learning -= 1;
                0.05
            } else if self.envelope > self.level {
                0.01
            } else {
                0.002
            };
            self.level += (self.envelope - self.level) * rate;
        } else {
            self.hold = self.hold.saturating_sub(1);
            // Sound that is steadily shut out may be the user speaking more
            // softly: give way, but slowly (0.2 dB per second).
            if db > LEVEL_RANGE.0 - self.depth {
                self.level -= 0.002;
            }
        }
        self.level = self.level.clamp(LEVEL_RANGE.0, LEVEL_RANGE.1);
        self.hold > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(db: f32, seconds: f32) -> Vec<f32> {
        let peak = 10f32.powf(db / 20.0) * std::f32::consts::SQRT_2;
        (0..(seconds * SAMPLE_RATE as f32) as usize)
            .map(|i| peak * (i as f32 * 0.03).sin())
            .collect()
    }

    fn rms_db(samples: &[f32]) -> f32 {
        let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
        10.0 * (power + 1e-12).log10()
    }

    #[test]
    fn quiet_voices_are_removed_once_the_user_has_spoken() {
        let mut gate = VoiceGate::default();
        let user = gate.process(&tone(-20.0, 4.0));
        assert!((rms_db(&user) - -20.0).abs() < 1.0);
        gate.process(&tone(-100.0, 0.5));
        let other = gate.process(&tone(-42.0, 5.0));
        assert!(rms_db(&other) < -90.0, "{}", rms_db(&other));
        // The user again, at once.
        let user = gate.process(&tone(-22.0, 1.0));
        assert!((rms_db(&user) - -22.0).abs() < 1.0);
    }

    #[test]
    fn a_shout_does_not_shut_out_normal_speech() {
        let mut gate = VoiceGate::default();
        gate.process(&tone(-26.0, 5.0));
        gate.process(&tone(-8.0, 1.5));
        gate.process(&tone(-100.0, 0.5));
        let normal = gate.process(&tone(-27.0, 2.0));
        assert!((rms_db(&normal) - -27.0).abs() < 1.5, "{}", rms_db(&normal));
    }

    #[test]
    fn chunk_sizes_do_not_matter() {
        let input = tone(-25.0, 1.0);
        let whole = VoiceGate::default().process(&input);
        let mut gate = VoiceGate::default();
        let pieces: Vec<f32> = input.chunks(333).flat_map(|c| gate.process(c)).collect();
        assert_eq!(whole, pieces);
        assert_eq!(input.len() - whole.len(), LOOKAHEAD_FRAMES * FRAME);
    }
}
