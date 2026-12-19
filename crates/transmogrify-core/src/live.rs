//! Voices that change speech while it is spoken, without turning it into
//! words: microphone → [`crate::rvc`] or a speech chip
//! ([`crate::classic::lpc`]) → virtual microphone.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use sherpa_onnx::LinearResampler;

use crate::classic::lpc::{self, LiveChip};
use crate::pipeline::{Ends, PipelineEvent};
use crate::rvc::host::RemoteRvc;
use crate::rvc::{installed, Manner, BLEND_MS};
use crate::SAMPLE_RATE;

/// A voice to change into.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveVoice {
    Rvc {
        model: PathBuf,
        index: Option<PathBuf>,
        manner: Manner,
    },
    /// One of Texas Instruments' speech chips, pitched `pitch` semitones
    /// higher than the speaker.
    Chip { chip: String, pitch: f32 },
}

impl LiveVoice {
    /// Whether changing from `self` to `other` needs another voice loaded,
    /// rather than settings changed.
    fn same_voice(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Rvc { model, index, .. },
                Self::Rvc {
                    model: m, index: i, ..
                },
            ) => (model, index) == (m, i),
            (Self::Chip { chip, .. }, Self::Chip { chip: c, .. }) => chip == c,
            _ => false,
        }
    }
}

/// Sound kept ready, because not every piece takes equally long (25 ms).
const CUSHION: usize = SAMPLE_RATE as usize / 40;
/// More than this waiting to be played is delay without use (90 ms).
const MAX_WAITING: usize = SAMPLE_RATE as usize * 9 / 100;
/// After a failure, the voice is started again, but not all the time.
const RETRY: Duration = Duration::from_secs(30);

/// The audio ends, while a live voice is in use; see [`Ends`].
struct Held<'a> {
    ends: &'a Ends,
    mic: Option<rtrb::Consumer<f32>>,
    voice: Option<rtrb::Producer<f32>>,
}

impl<'a> Held<'a> {
    fn new(ends: &'a Ends) -> Self {
        Self {
            ends,
            mic: None,
            voice: None,
        }
    }

    /// Both ends, once the other workers have let go of them.
    fn both(&mut self) -> Option<(&mut rtrb::Consumer<f32>, &mut rtrb::Producer<f32>)> {
        if self.mic.is_none() {
            self.mic = self.ends.take_mic();
        }
        if self.voice.is_none() {
            self.voice = self.ends.take_voice();
        }
        Some((self.mic.as_mut()?, self.voice.as_mut()?))
    }

    /// Throws away what was said, if the microphone is held.
    fn skip(&mut self) {
        if let Some(mic) = self.mic.as_mut() {
            skip(mic);
        }
    }

    fn release(&mut self) {
        if let Some(mic) = self.mic.take() {
            self.ends.put_mic(mic);
        }
        if let Some(voice) = self.voice.take() {
            self.ends.put_voice(voice);
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// Runs until `stop` is set. The audio ends are held only while `live` is
/// set: otherwise a voice that speaks words is in use, and the loaded
/// voice waits here to be used again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    models_root: &Path,
    mut voice: LiveVoice,
    ends: &Ends,
    stop: &AtomicBool,
    live: &AtomicBool,
    speaking: &AtomicBool,
    events: &mpsc::Sender<PipelineEvent>,
    voices: &mpsc::Receiver<LiveVoice>,
) {
    let mut held = Held::new(ends);
    let mut failed: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let mut worked = false;
        let result = Worker::start(models_root, &voice, stop).and_then(|mut worker| {
            worked = true;
            // Unless another kind of voice was chosen meanwhile.
            if live.load(Ordering::Relaxed) {
                let _ = events.send(PipelineEvent::VoiceReady);
            }
            worker.run(&mut voice, &mut held, stop, live, speaking, events, voices)
        });
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Err(err) = result else { break };
        if worked && failed.is_none_or(|last| last.elapsed() > RETRY) {
            log::warn!("starting the voice again: {err:#}");
            failed = Some(Instant::now());
            continue;
        }
        if live.load(Ordering::Relaxed) {
            let _ = events.send(PipelineEvent::VoiceFailed(format!("{err:#}")));
        } else {
            log::warn!("the waiting live voice could not be loaded: {err:#}");
        }
        // Another voice may work, or this one again when it is chosen.
        failed = None;
        while !stop.load(Ordering::Relaxed) {
            if live.load(Ordering::Relaxed) {
                held.both();
                held.skip();
            } else {
                held.release();
            }
            if let Ok(other) = voices.recv_timeout(Duration::from_millis(100)) {
                voice = other;
                break;
            }
        }
    }
}

/// Throws away what nobody will change any more.
fn skip(mic: &mut rtrb::Consumer<f32>) {
    let stale = mic.slots();
    if let Ok(chunk) = mic.read_chunk(stale) {
        chunk.commit_all();
    }
}

/// What changes the voice.
enum Engine {
    Rvc,
    Chip(Box<LiveChip>),
}

struct Worker<'a> {
    models_root: PathBuf,
    /// Kept once started, with the voices it keeps ready, while a chip is
    /// in use.
    rvc: Option<RemoteRvc>,
    engine: Engine,
    /// To the engine's sample rate, and from the voice's.
    down: LinearResampler,
    up: Option<LinearResampler>,
    stop: &'a AtomicBool,
    /// Speech at the engine's rate that is not a whole piece yet.
    heard: Vec<f32>,
}

/// Speech RVC voices hear, in Hz.
const RVC_RATE: u32 = 16_000;

fn resampler(from: u32, to: u32) -> Result<LinearResampler> {
    LinearResampler::create(from as i32, to as i32).context("could not create the resampler")
}

impl<'a> Worker<'a> {
    fn start(models_root: &Path, voice: &LiveVoice, stop: &'a AtomicBool) -> Result<Self> {
        let mut worker = Self {
            models_root: models_root.to_path_buf(),
            rvc: None,
            engine: Engine::Rvc,
            down: resampler(SAMPLE_RATE, RVC_RATE)?,
            up: None,
            stop,
            heard: Vec::new(),
        };
        worker.load(voice)?;
        Ok(worker)
    }

    fn load(&mut self, voice: &LiveVoice) -> Result<()> {
        let stop = self.stop;
        let stopped = || stop.load(Ordering::Relaxed);
        let rate = match voice {
            LiveVoice::Rvc {
                model,
                index,
                manner,
            } => {
                if self.rvc.is_none() {
                    if !installed(&self.models_root) {
                        anyhow::bail!("the models for RVC voices are not installed");
                    }
                    self.rvc = Some(RemoteRvc::start(&self.models_root)?);
                }
                let rvc = self.rvc.as_mut().expect("started above");
                rvc.set_manner(*manner)?;
                let rate = rvc.load(model, index.as_deref(), &stopped)?;
                self.engine = Engine::Rvc;
                self.down = resampler(SAMPLE_RATE, RVC_RATE)?;
                rate
            }
            LiveVoice::Chip { chip, pitch } => {
                let chip = lpc::chip(chip)
                    .with_context(|| format!("there is no speech chip called {chip}"))?;
                self.engine = Engine::Chip(Box::new(LiveChip::new(chip, *pitch)));
                self.down = resampler(SAMPLE_RATE, lpc::RATE)?;
                lpc::RATE
            }
        };
        self.up = (rate != SAMPLE_RATE)
            .then(|| resampler(rate, SAMPLE_RATE))
            .transpose()?;
        self.heard.clear();
        Ok(())
    }

    /// Changes settings that need no other voice.
    fn adjust(&mut self, voice: &LiveVoice) -> Result<()> {
        match (voice, &mut self.engine) {
            (LiveVoice::Rvc { manner, .. }, Engine::Rvc) => {
                if let Some(rvc) = &mut self.rvc {
                    rvc.set_manner(*manner)?;
                }
            }
            (LiveVoice::Chip { pitch, .. }, Engine::Chip(chip)) => chip.set_shift(*pitch),
            _ => {}
        }
        Ok(())
    }

    /// Samples at the engine's rate that make a piece.
    fn piece(&self) -> usize {
        match &self.engine {
            Engine::Rvc => self.rvc.as_ref().map_or(1, RemoteRvc::piece),
            Engine::Chip(_) => lpc::FRAME,
        }
    }

    fn reset(&mut self) -> Result<()> {
        self.heard.clear();
        match &mut self.engine {
            Engine::Rvc => {
                if let Some(rvc) = &mut self.rvc {
                    rvc.reset()?;
                }
            }
            Engine::Chip(chip) => chip.reset(),
        }
        Ok(())
    }

    /// From the start of a piece until it is played, besides waiting.
    fn delay(&self, piece: usize, took: Duration) -> Duration {
        match &self.engine {
            Engine::Rvc => {
                Duration::from_millis(
                    piece as u64 * 1000 / u64::from(RVC_RATE) + u64::from(BLEND_MS),
                ) + took
            }
            Engine::Chip(_) => {
                Duration::from_millis(lpc::DELAY as u64 * 1000 / u64::from(lpc::RATE)) + took
            }
        }
    }

    fn change(&mut self, speech: Vec<f32>) -> Result<Vec<f32>> {
        let stop = self.stop;
        match &mut self.engine {
            Engine::Rvc => self
                .rvc
                .as_mut()
                .context("RVC is not running")?
                .change(speech, &|| stop.load(Ordering::Relaxed)),
            Engine::Chip(chip) => Ok(chip.change(&speech)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        voice: &mut LiveVoice,
        held: &mut Held,
        stop: &AtomicBool,
        live: &AtomicBool,
        speaking: &AtomicBool,
        events: &mpsc::Sender<PipelineEvent>,
        voices: &mpsc::Receiver<LiveVoice>,
    ) -> Result<()> {
        // What was said while the voice was loading is old by now.
        held.skip();
        let mut active = false;
        let mut reported: Option<Instant> = None;
        let mut samples = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if let Some(new) = voices.try_iter().last() {
                if voice.same_voice(&new) {
                    self.adjust(&new)?;
                } else {
                    self.load(&new)?;
                    held.skip();
                }
                *voice = new;
                if live.load(Ordering::Relaxed) {
                    let _ = events.send(PipelineEvent::VoiceReady);
                }
            }
            let in_use = live.load(Ordering::Relaxed);
            if !in_use {
                // A voice that speaks words is in use; this one waits.
                held.release();
            }
            if !in_use || !speaking.load(Ordering::Relaxed) {
                // Or the real voice is in use.
                held.skip();
                if std::mem::take(&mut active) {
                    self.reset()?;
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let Some((mic, _)) = held.both() else {
                // Still in use by the other kind of voice, for a moment.
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            if !active {
                // What was said before is old by now.
                skip(mic);
                active = true;
            }
            samples.clear();
            let available = mic.slots();
            if let Ok(chunk) = mic.read_chunk(available) {
                samples.extend(chunk);
            }
            if samples.is_empty() {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            self.heard.extend(self.down.resample(&samples, false));
            let piece = self.piece();
            if self.heard.len() > 3 * piece.max(lpc::FRAME * 4) {
                // Something held it up; go on with what is said now.
                log::debug!("skipping {} samples", self.heard.len() - piece);
                self.heard.drain(..self.heard.len() - piece);
            }
            while self.heard.len() >= piece && !stop.load(Ordering::Relaxed) {
                let speech: Vec<f32> = self.heard.drain(..piece).collect();
                let started = Instant::now();
                let sound = self.change(speech)?;
                let took = started.elapsed();
                let sound = match &self.up {
                    Some(up) => up.resample(&sound, false),
                    None => sound,
                };
                let waiting = match held.both() {
                    Some((_, out)) => play(out, &sound),
                    None => 0,
                };
                // Silence takes no time at all.
                let speech = sound.iter().any(|s| s.abs() > 0.003);
                if speech && reported.is_none_or(|last| last.elapsed() > Duration::from_secs(1)) {
                    reported = Some(Instant::now());
                    let delay = self.delay(piece, took)
                        + Duration::from_millis(waiting as u64 * 1000 / u64::from(SAMPLE_RATE));
                    let _ = events.send(PipelineEvent::Delay(delay));
                }
            }
        }
        Ok(())
    }
}

/// Queues sound for the virtual microphone, and returns how much was waiting
/// there.
fn play(out: &mut rtrb::Producer<f32>, sound: &[f32]) -> usize {
    let mut waiting = out.buffer().capacity() - out.slots();
    if waiting > MAX_WAITING && sound.iter().all(|s| s.abs() < 0.003) {
        // Catch up where nobody notices.
        return waiting;
    }
    let mut silence = 0;
    if waiting == 0 {
        silence = CUSHION;
        waiting = CUSHION;
    }
    let all = std::iter::repeat_n(0.0, silence).chain(sound.iter().copied());
    let count = out.slots().min(silence + sound.len());
    if let Ok(chunk) = out.write_chunk_uninit(count) {
        chunk.fill_from_iter(all);
    }
    waiting
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cushion_goes_first() {
        let (mut out, mut played) = rtrb::RingBuffer::new(20_000);
        assert_eq!(play(&mut out, &[0.5; 3840]), CUSHION);
        assert_eq!(played.slots(), CUSHION + 3840);
        assert_eq!(played.pop(), Ok(0.0));
        // No second one while there is something to play.
        assert_eq!(play(&mut out, &[0.5; 3840]), CUSHION + 3839);
        assert_eq!(played.slots(), CUSHION + 2 * 3840 - 1);
        // Silence is left out if too much is waiting; speech never is.
        play(&mut out, &[0.0; 3840]);
        assert_eq!(played.slots(), CUSHION + 2 * 3840 - 1);
        play(&mut out, &[0.5; 3840]);
        assert_eq!(played.slots(), CUSHION + 3 * 3840 - 1);
    }
}
