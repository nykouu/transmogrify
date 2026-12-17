//! Voices that change speech while it is spoken, without turning it into
//! words: microphone → [`crate::rvc`] → virtual microphone.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use sherpa_onnx::LinearResampler;

use crate::audio::PipelineIo;
use crate::pipeline::PipelineEvent;
use crate::rvc::host::RemoteRvc;
use crate::rvc::{installed, Manner, BLEND_MS};
use crate::SAMPLE_RATE;

/// A voice to change into.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveVoice {
    pub model: PathBuf,
    pub index: Option<PathBuf>,
    pub manner: Manner,
}

/// Sound kept ready, because not every piece takes equally long (25 ms).
const CUSHION: usize = SAMPLE_RATE as usize / 40;
/// More than this waiting to be played is delay without use (90 ms).
const MAX_WAITING: usize = SAMPLE_RATE as usize * 9 / 100;
/// After a failure, the voice is started again, but not all the time.
const RETRY: Duration = Duration::from_secs(30);

/// Runs until `stop` is set, then gives the audio ends back.
pub(crate) fn run(
    models_root: &Path,
    mut voice: LiveVoice,
    mut io: PipelineIo,
    stop: &AtomicBool,
    speaking: &AtomicBool,
    events: &mpsc::Sender<PipelineEvent>,
    voices: &mpsc::Receiver<LiveVoice>,
) -> PipelineIo {
    let mut failed: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let mut worked = false;
        let result = Worker::start(models_root, &voice, stop).and_then(|mut worker| {
            worked = true;
            let _ = events.send(PipelineEvent::VoiceReady);
            worker.run(&mut voice, &mut io, stop, speaking, events, voices)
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
        let _ = events.send(PipelineEvent::VoiceFailed(format!("{err:#}")));
        // Another voice may work.
        failed = None;
        while !stop.load(Ordering::Relaxed) {
            skip(&mut io.mic);
            if let Ok(other) = voices.recv_timeout(Duration::from_millis(100)) {
                voice = other;
                break;
            }
        }
    }
    io
}

/// Throws away what nobody will change any more.
fn skip(mic: &mut rtrb::Consumer<f32>) {
    let stale = mic.slots();
    if let Ok(chunk) = mic.read_chunk(stale) {
        chunk.commit_all();
    }
}

struct Worker<'a> {
    rvc: RemoteRvc,
    /// To 16 kHz, and from the voice's sample rate.
    down: LinearResampler,
    up: Option<LinearResampler>,
    stop: &'a AtomicBool,
    /// Speech at 16 kHz that is not a whole piece yet.
    heard: Vec<f32>,
}

impl<'a> Worker<'a> {
    fn start(models_root: &Path, voice: &LiveVoice, stop: &'a AtomicBool) -> Result<Self> {
        if !installed(models_root) {
            anyhow::bail!("the models for RVC voices are not installed");
        }
        let mut worker = Self {
            rvc: RemoteRvc::start(models_root)?,
            down: LinearResampler::create(SAMPLE_RATE as i32, 16_000)
                .context("could not create the resampler")?,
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
        self.rvc.set_manner(voice.manner)?;
        let rate = self
            .rvc
            .load(&voice.model, voice.index.as_deref(), &stopped)?;
        self.up = (rate != SAMPLE_RATE)
            .then(|| LinearResampler::create(rate as i32, SAMPLE_RATE as i32))
            .map(|resampler| resampler.context("could not create the resampler"))
            .transpose()?;
        self.heard.clear();
        Ok(())
    }

    fn run(
        &mut self,
        voice: &mut LiveVoice,
        io: &mut PipelineIo,
        stop: &AtomicBool,
        speaking: &AtomicBool,
        events: &mpsc::Sender<PipelineEvent>,
        voices: &mpsc::Receiver<LiveVoice>,
    ) -> Result<()> {
        // What was said while the voice was loading is old by now.
        skip(&mut io.mic);
        let mut active = false;
        let mut reported: Option<Instant> = None;
        let mut samples = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if let Some(new) = voices.try_iter().last() {
                let same = (&new.model, &new.index) == (&voice.model, &voice.index);
                *voice = new;
                if same {
                    self.rvc.set_manner(voice.manner)?;
                } else {
                    self.load(voice)?;
                    skip(&mut io.mic);
                }
                let _ = events.send(PipelineEvent::VoiceReady);
            }
            if !speaking.load(Ordering::Relaxed) {
                // The real voice is in use.
                skip(&mut io.mic);
                if std::mem::take(&mut active) {
                    self.heard.clear();
                    self.rvc.reset()?;
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            active = true;
            samples.clear();
            let available = io.mic.slots();
            if let Ok(chunk) = io.mic.read_chunk(available) {
                samples.extend(chunk);
            }
            if samples.is_empty() {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            self.heard.extend(self.down.resample(&samples, false));
            let piece = self.rvc.piece();
            if self.heard.len() > 3 * piece {
                // Something held it up; go on with what is said now.
                log::debug!("skipping {} samples", self.heard.len() - piece);
                self.heard.drain(..self.heard.len() - piece);
            }
            while self.heard.len() >= piece && !stop.load(Ordering::Relaxed) {
                let speech: Vec<f32> = self.heard.drain(..piece).collect();
                let started = Instant::now();
                let sound = self.rvc.change(speech, &|| stop.load(Ordering::Relaxed))?;
                let took = started.elapsed();
                let sound = match &self.up {
                    Some(up) => up.resample(&sound, false),
                    None => sound,
                };
                let waiting = play(&mut io.voice, &sound);
                // Silence takes no time at all.
                let speech = sound.iter().any(|s| s.abs() > 0.003);
                if speech && reported.is_none_or(|last| last.elapsed() > Duration::from_secs(1)) {
                    reported = Some(Instant::now());
                    // From the start of a piece until it is heard.
                    let delay = Duration::from_millis(
                        piece as u64 / 16
                            + u64::from(BLEND_MS)
                            + waiting as u64 * 1000 / u64::from(SAMPLE_RATE),
                    ) + took;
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
