//! Classic formant voices, made on the processor with no model to download:
//!
//! - **SharpVox** (C++, MIT), in the manner of DECtalk: Paul, Betty, Kit…
//! - **Whackintalk** (ported from TypeScript, MIT), a recreation of the
//!   MacinTalk voices: Fred, Zarvox, the singing Bells…

pub mod macintalk;
pub mod sharpvox;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

use crate::tts::{VoiceBackend, VoiceCaps, VoiceParams};

/// Both engines speak at this rate.
pub const SAMPLE_RATE: u32 = macintalk::SAMPLE_RATE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    SharpVox,
    Whackintalk,
}

impl Engine {
    pub const ALL: [Engine; 2] = [Engine::SharpVox, Engine::Whackintalk];

    /// Its name, which is not translated.
    pub fn name(self) -> &'static str {
        match self {
            Engine::SharpVox => "SharpVox",
            Engine::Whackintalk => "Whackintalk",
        }
    }

    /// Its voices: id and name.
    pub fn voices(self) -> Vec<(&'static str, &'static str)> {
        match self {
            Engine::SharpVox => sharpvox::VOICES.to_vec(),
            Engine::Whackintalk => macintalk::voices().iter().map(|v| (v.id, v.name)).collect(),
        }
    }
}

/// A classic voice, as a preset keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassicVoice {
    pub engine: Engine,
    pub voice: String,
    /// Semitones above the voice's own pitch.
    #[serde(default)]
    pub pitch: f32,
}

/// Speaks with whichever classic voice the parameters name.
#[derive(Default)]
pub struct ClassicBackend {
    sharpvox: Option<sharpvox::SharpVox>,
}

/// Whackintalk peaks at 0.89; this brings it near the other voices.
const WHACKINTALK_GAIN: f32 = 0.7;

impl VoiceBackend for ClassicBackend {
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn capabilities(&self) -> VoiceCaps {
        VoiceCaps {
            cloning: false,
            speakers: 0,
        }
    }

    fn prepare(&mut self, params: &VoiceParams) -> Result<()> {
        let voice = params
            .classic
            .as_deref()
            .ok_or_else(|| anyhow!("no classic voice was chosen"))?;
        match voice.engine {
            Engine::SharpVox => {
                if self.sharpvox.is_none() {
                    let engine = sharpvox::SharpVox::new()?;
                    debug_assert_eq!(engine.sample_rate(), SAMPLE_RATE);
                    self.sharpvox = Some(engine);
                }
                Ok(())
            }
            Engine::Whackintalk => macintalk::voice(&voice.voice)
                .map(|_| ())
                .ok_or_else(|| anyhow!("Whackintalk has no voice called {}", voice.voice)),
        }
    }

    fn synthesize(&mut self, text: &str, params: &VoiceParams) -> Result<Vec<f32>> {
        let mut all = Vec::new();
        self.stream(text, params, &mut |samples| {
            all.extend_from_slice(samples);
            true
        })?;
        Ok(all)
    }

    fn stream(
        &mut self,
        text: &str,
        params: &VoiceParams,
        sink: &mut dyn FnMut(&[f32]) -> bool,
    ) -> Result<()> {
        self.prepare(params)?;
        let voice = params.classic.as_deref().expect("checked by prepare");
        let speed = params.speed.clamp(0.5, 2.0);
        let pitch = (voice.pitch.clamp(-24.0, 24.0) / 12.0).exp2();
        match voice.engine {
            Engine::SharpVox => {
                let engine = self.sharpvox.as_mut().expect("made by prepare");
                engine.set_voice(&voice.voice, speed, pitch)?;
                let mut going = true;
                engine.speak(text, &mut |samples| {
                    if going {
                        going = sink(samples);
                    }
                })
            }
            Engine::Whackintalk => {
                let v = macintalk::voice(&voice.voice).expect("checked by prepare");
                let options = macintalk::Options {
                    rate: Some(v.rate * f64::from(speed)),
                    pitch: Some(v.base_pitch * f64::from(pitch)),
                };
                let mut samples = macintalk::speak(text, v, options);
                for s in &mut samples {
                    *s *= WHACKINTALK_GAIN;
                }
                sink(&samples);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn params(engine: Engine, voice: &str, pitch: f32, speed: f32) -> VoiceParams {
        VoiceParams {
            speed,
            classic: Some(Arc::new(ClassicVoice {
                engine,
                voice: voice.into(),
                pitch,
            })),
            ..VoiceParams::default()
        }
    }

    #[test]
    fn both_engines_speak_every_voice() {
        let mut backend = ClassicBackend::default();
        for engine in Engine::ALL {
            for (id, _) in engine.voices() {
                let samples = backend
                    .synthesize("Good morning, everyone.", &params(engine, id, 0.0, 1.0))
                    .unwrap();
                let seconds = samples.len() as f32 / SAMPLE_RATE as f32;
                assert!(
                    (0.5..5.0).contains(&seconds),
                    "{} {id}: {seconds} s",
                    engine.name()
                );
                let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
                assert!(
                    (0.05..=1.0).contains(&peak),
                    "{} {id}: peak {peak}",
                    engine.name()
                );
            }
        }
        assert!(backend
            .prepare(&params(Engine::Whackintalk, "nobody", 0.0, 1.0))
            .is_err());
    }

    #[test]
    fn speed_and_pitch_apply() {
        let mut backend = ClassicBackend::default();
        for (engine, id) in [(Engine::SharpVox, "paul"), (Engine::Whackintalk, "fred")] {
            let mut length = |speed| {
                backend
                    .synthesize(
                        "This should take a while to say.",
                        &params(engine, id, 0.0, speed),
                    )
                    .unwrap()
                    .len()
            };
            let (normal, fast) = (length(1.0), length(1.6));
            assert!(fast < normal * 85 / 100, "{id}: {fast} vs {normal}");
        }
        let pitch_of = |backend: &mut ClassicBackend, pitch| {
            let samples = backend
                .synthesize("Ahhhh.", &params(Engine::Whackintalk, "zarvox", pitch, 1.0))
                .unwrap();
            let track = crate::utau::pitch::track(&samples, SAMPLE_RATE, 256);
            crate::utau::pitch::median(&track).unwrap()
        };
        let (low, high) = (pitch_of(&mut backend, 0.0), pitch_of(&mut backend, 12.0));
        assert!((high / low - 2.0).abs() < 0.1, "{low} Hz, then {high} Hz");
    }
}
