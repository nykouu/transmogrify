//! The voice pipeline: microphone audio → text → synthesized speech.
//!
//! Two worker threads sit between the audio engine's queues:
//!
//! ```text
//! mic tap ──▶ [listen thread: speech recognition, phrase commits]
//!                         │ committed phrases
//!                         ▼
//!             [speak thread: voice backend, resampling] ──▶ voice queue
//! ```
//!
//! A phrase is committed (sent to be spoken) when the speaker pauses, or
//! earlier when enough words have piled up, so long sentences start coming
//! out before they are finished.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _, Result};
use sherpa_onnx::LinearResampler;

use crate::audio::PipelineIo;
use crate::models::DEFAULT_STT_MODEL;
use crate::stt::{Hypothesis, SherpaStreaming, SpeechToText};
use crate::tts::{SherpaVoice, VoiceBackend, VoiceModel, VoiceParams};
use crate::SAMPLE_RATE;

/// Commit early once this many words are waiting…
const MAX_PENDING_WORDS: usize = 8;
/// …but keep the newest words back, since the recognizer may still revise
/// them.
const HOLD_BACK_WORDS: usize = 2;

/// Decides which words of the running hypothesis are ready to be spoken.
#[derive(Debug, Default)]
pub struct Committer {
    /// Words of the current utterance that were already committed.
    committed: usize,
}

impl Committer {
    /// Takes the latest hypothesis and returns a phrase to speak, if any.
    pub fn update(&mut self, hypothesis: &Hypothesis) -> Option<String> {
        let words: Vec<&str> = hypothesis.text.split_whitespace().collect();
        // The recognizer may shorten its hypothesis; never index past it.
        let start = self.committed.min(words.len());

        let end = if hypothesis.is_final {
            self.committed = 0;
            words.len()
        } else if words.len() - start >= MAX_PENDING_WORDS {
            self.committed = words.len() - HOLD_BACK_WORDS;
            self.committed
        } else {
            return None;
        };

        let phrase = words[start..end].join(" ");
        (!phrase.is_empty()).then_some(phrase)
    }

    /// Words of `text` that have not been committed yet.
    pub fn pending<'a>(&self, text: &'a str) -> impl Iterator<Item = &'a str> {
        text.split_whitespace().skip(self.committed)
    }
}

/// Which voice model to use, and how.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSelection {
    pub model: VoiceModel,
    pub params: VoiceParams,
}

/// What the pipeline tells the app.
#[derive(Debug, Clone)]
pub enum PipelineEvent {
    /// Speech recognition is loaded and listening.
    Ready,
    /// The selected voice is loaded and can speak.
    VoiceReady,
    /// The selected voice could not be loaded or used.
    VoiceFailed(String),
    /// The utterance in progress changed (words not yet committed).
    Partial(String),
    /// A phrase was sent to be spoken.
    Committed(String),
    /// A phrase started playing.
    Spoke {
        text: String,
        /// Time from the end of the last spoken word (or from pressing
        /// Enter, for typed text) to the start of the synthesized audio.
        latency: Duration,
        /// Part of that time spent in the voice backend.
        synthesis: Duration,
    },
    /// A preview finished; the audio is mono at the pipeline sample rate
    /// and is meant for the user's own speakers.
    Preview(Vec<f32>),
    /// A worker failed; the pipeline has stopped.
    Failed(String),
}

enum Job {
    /// Speak on the virtual microphone.
    Speak {
        text: String,
        /// The speaker paused after this phrase (as opposed to an early
        /// commit in the middle of a sentence).
        pause_after: bool,
        /// When the words were said (or typed).
        heard_at: Instant,
        /// Typed text is spoken even while the real voice is selected.
        typed: bool,
    },
    /// Switch to another voice.
    SetVoice(VoiceSelection),
    /// Synthesize a sample with some voice, for the user only.
    Preview { text: String, voice: VoiceSelection },
}

/// Handle to the running pipeline. Dropping it stops the workers.
pub struct Pipeline {
    stop: Arc<AtomicBool>,
    speaking: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    events: mpsc::Receiver<PipelineEvent>,
    jobs: mpsc::Sender<Job>,
}

impl Pipeline {
    /// Starts the workers with models from `models_root` (see
    /// [`crate::models::models_dir`]). Model loading happens on the worker
    /// threads, so this returns immediately; wait for
    /// [`PipelineEvent::Ready`] and [`PipelineEvent::VoiceReady`].
    pub fn start(io: PipelineIo, models_root: &Path, voice: VoiceSelection) -> Result<Self> {
        let stt_dir = models_root.join(DEFAULT_STT_MODEL);
        if !stt_dir.is_dir() {
            bail!("speech model not found: {}", stt_dir.display());
        }

        let stop = Arc::new(AtomicBool::new(false));
        let speaking = Arc::new(AtomicBool::new(false));
        let (events_tx, events) = mpsc::channel();
        let (jobs, jobs_rx) = mpsc::channel::<Job>();
        let PipelineIo {
            mic,
            voice: voice_out,
        } = io;
        let threads = worker_threads();

        let listen = {
            let stop = stop.clone();
            let events = events_tx.clone();
            let jobs = jobs.clone();
            std::thread::Builder::new()
                .name("transmogrify-listen".into())
                .spawn(move || {
                    let result = SherpaStreaming::load(&stt_dir, threads)
                        .and_then(|stt| listen_loop(stt, mic, &stop, &events, &jobs));
                    if let Err(err) = result {
                        let _ = events.send(PipelineEvent::Failed(format!("{err:#}")));
                    }
                })
                .context("could not start the listening thread")?
        };

        let speak = {
            let mut speaker = Speaker {
                models_root: models_root.to_path_buf(),
                threads,
                backends: HashMap::new(),
                selection: voice,
                out: voice_out,
                stop: stop.clone(),
                speaking: speaking.clone(),
                events: events_tx,
            };
            std::thread::Builder::new()
                .name("transmogrify-speak".into())
                .spawn(move || speaker.run(jobs_rx))
                .context("could not start the speaking thread")?
        };

        Ok(Self {
            stop,
            speaking,
            threads: vec![listen, speak],
            events,
            jobs,
        })
    }

    /// Turns synthesis of recognized speech on or off. While off, speech
    /// is still transcribed but not spoken (the real voice is in use).
    pub fn set_speaking(&self, speaking: bool) {
        self.speaking.store(speaking, Ordering::Relaxed);
    }

    /// Switches to another voice. [`PipelineEvent::VoiceReady`] or
    /// [`PipelineEvent::VoiceFailed`] follows.
    pub fn set_voice(&self, voice: VoiceSelection) {
        let _ = self.jobs.send(Job::SetVoice(voice));
    }

    /// Speaks typed text on the virtual microphone with the current voice.
    pub fn say(&self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            let _ = self.jobs.send(Job::Speak {
                text: text.to_string(),
                pause_after: true,
                heard_at: Instant::now(),
                typed: true,
            });
        }
    }

    /// Synthesizes `text` with `voice` without touching the virtual
    /// microphone. The audio arrives as [`PipelineEvent::Preview`].
    pub fn preview(&self, text: &str, voice: VoiceSelection) {
        let _ = self.jobs.send(Job::Preview {
            text: text.to_string(),
            voice,
        });
    }

    /// Next pending event, if any. Call this regularly from the UI.
    pub fn poll_event(&self) -> Option<PipelineEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Threads per model: half the cores, between 1 and 4, leaving room for a
/// game.
fn worker_threads() -> i32 {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 4) as i32
}

fn listen_loop(
    mut stt: impl SpeechToText,
    mut mic: rtrb::Consumer<f32>,
    stop: &AtomicBool,
    events: &mpsc::Sender<PipelineEvent>,
    jobs: &mpsc::Sender<Job>,
) -> Result<()> {
    // Feed the recognizer 20 ms at a time.
    const CHUNK: usize = SAMPLE_RATE as usize / 50;
    let mut committer = Committer::default();
    let mut buffer = Vec::with_capacity(CHUNK * 8);
    let _ = events.send(PipelineEvent::Ready);

    while !stop.load(Ordering::Relaxed) {
        let available = mic.slots();
        if available < CHUNK {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        buffer.clear();
        if let Ok(chunk) = mic.read_chunk(available) {
            buffer.extend(chunk);
        }

        let Some(hypothesis) = stt.accept(SAMPLE_RATE, &buffer) else {
            continue;
        };
        if let Some(text) = committer.update(&hypothesis) {
            let heard_at = Instant::now()
                .checked_sub(Duration::from_secs_f32(hypothesis.seconds_since_last_word))
                .unwrap_or_else(Instant::now);
            let _ = events.send(PipelineEvent::Committed(text.clone()));
            let job = Job::Speak {
                text,
                pause_after: hypothesis.is_final,
                heard_at,
                typed: false,
            };
            if jobs.send(job).is_err() {
                break;
            }
        }
        let pending = if hypothesis.is_final {
            String::new()
        } else {
            committer
                .pending(&hypothesis.text)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = events.send(PipelineEvent::Partial(pending));
    }
    Ok(())
}

/// Recognized text has no punctuation, which makes voices read every phrase
/// in the same flat way. A full stop where the speaker paused and a comma
/// where a sentence carries on gives them a natural fall or continuation.
fn punctuate(text: &str, pause_after: bool) -> String {
    let text = text.trim();
    if text.is_empty() || text.ends_with(['.', '!', '?', ',', ';', ':', '…']) {
        return text.to_string();
    }
    format!("{text}{}", if pause_after { "." } else { "," })
}

/// The speaking worker: owns the loaded voice models and the output queue.
struct Speaker {
    models_root: PathBuf,
    threads: i32,
    /// Loaded models stay in memory so switching back is instant.
    backends: HashMap<VoiceModel, SherpaVoice>,
    selection: VoiceSelection,
    out: rtrb::Producer<f32>,
    stop: Arc<AtomicBool>,
    speaking: Arc<AtomicBool>,
    events: mpsc::Sender<PipelineEvent>,
}

impl Speaker {
    fn run(&mut self, jobs: mpsc::Receiver<Job>) {
        self.announce_voice();
        while !self.stop.load(Ordering::Relaxed) {
            let job = match jobs.recv_timeout(Duration::from_millis(100)) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            match job {
                Job::SetVoice(selection) => {
                    self.selection = selection;
                    self.announce_voice();
                }
                Job::Speak {
                    text,
                    pause_after,
                    heard_at,
                    typed,
                } => {
                    if !typed && !self.speaking.load(Ordering::Relaxed) {
                        continue;
                    }
                    let selection = self.selection.clone();
                    let started = Instant::now();
                    match self.synthesize(&punctuate(&text, pause_after), &selection) {
                        Ok(samples) => {
                            let _ = self.events.send(PipelineEvent::Spoke {
                                text,
                                latency: heard_at.elapsed(),
                                synthesis: started.elapsed(),
                            });
                            self.play(&samples, typed);
                        }
                        Err(err) => log::warn!("could not speak “{text}”: {err:#}"),
                    }
                }
                Job::Preview { text, voice } => match self.synthesize(&text, &voice) {
                    Ok(samples) => {
                        let _ = self.events.send(PipelineEvent::Preview(samples));
                    }
                    Err(err) => {
                        let _ = self
                            .events
                            .send(PipelineEvent::VoiceFailed(format!("{err:#}")));
                    }
                },
            }
        }
    }

    /// Loads the selected voice and reports whether it is usable.
    fn announce_voice(&mut self) {
        let model = self.selection.model;
        let event = match self.backend(model) {
            Ok(_) => PipelineEvent::VoiceReady,
            Err(err) => PipelineEvent::VoiceFailed(format!("{err:#}")),
        };
        let _ = self.events.send(event);
    }

    fn backend(&mut self, model: VoiceModel) -> Result<&mut SherpaVoice> {
        if !self.backends.contains_key(&model) {
            let dir = self.models_root.join(model.folder());
            if !dir.is_dir() {
                bail!("voice model not found: {}", dir.display());
            }
            let backend = model.load(&dir, self.threads)?;
            self.backends.insert(model, backend);
        }
        Ok(self.backends.get_mut(&model).expect("inserted above"))
    }

    /// Speaks `text` and returns audio at the pipeline sample rate.
    fn synthesize(&mut self, text: &str, selection: &VoiceSelection) -> Result<Vec<f32>> {
        let backend = self.backend(selection.model)?;
        let samples = backend.synthesize(text, &selection.params)?;
        let resampler = LinearResampler::create(backend.sample_rate() as i32, SAMPLE_RATE as i32)
            .context("could not create the output resampler")?;
        Ok(resampler.resample(&samples, true))
    }

    /// Queues audio for the virtual microphone, waiting whenever the queue
    /// is full. Recognized speech is abandoned if the user switches back
    /// to their real voice; typed text always finishes.
    fn play(&mut self, samples: &[f32], typed: bool) {
        let mut rest = samples;
        while !rest.is_empty() {
            if self.stop.load(Ordering::Relaxed)
                || (!typed && !self.speaking.load(Ordering::Relaxed))
            {
                break;
            }
            let room = self.out.slots().min(rest.len());
            if room == 0 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if let Ok(mut chunk) = self.out.write_chunk(room) {
                let (first, second) = chunk.as_mut_slices();
                first.copy_from_slice(&rest[..first.len()]);
                second.copy_from_slice(&rest[first.len()..room]);
                chunk.commit_all();
            }
            rest = &rest[room..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hyp(text: &str, is_final: bool) -> Hypothesis {
        Hypothesis {
            text: text.into(),
            is_final,
            seconds_since_last_word: 0.0,
        }
    }

    #[test]
    fn short_phrases_wait_for_the_pause() {
        let mut c = Committer::default();
        assert_eq!(c.update(&hyp("hello", false)), None);
        assert_eq!(c.update(&hyp("hello there", false)), None);
        assert_eq!(
            c.update(&hyp("hello there", true)),
            Some("hello there".into())
        );
    }

    #[test]
    fn long_runs_commit_early_and_hold_back_the_newest_words() {
        let mut c = Committer::default();
        assert_eq!(
            c.update(&hyp("one two three four five six seven", false)),
            None
        );
        assert_eq!(
            c.update(&hyp("one two three four five six seven eight", false)),
            Some("one two three four five six".into())
        );
        // The pause commits only what is left.
        assert_eq!(
            c.update(&hyp("one two three four five six seven eight nine", true)),
            Some("seven eight nine".into())
        );
        // The next utterance starts fresh.
        assert_eq!(c.update(&hyp("again", true)), Some("again".into()));
    }

    #[test]
    fn punctuation_marks_pauses_and_continuations() {
        assert_eq!(punctuate("hello there", true), "hello there.");
        assert_eq!(punctuate("and then we", false), "and then we,");
        assert_eq!(punctuate("really?", true), "really?");
        assert_eq!(punctuate("  ", true), "");
    }

    #[test]
    fn a_final_with_nothing_new_commits_nothing() {
        let mut c = Committer::default();
        assert_eq!(c.update(&hyp("", true)), None);
    }

    #[test]
    fn a_shrinking_hypothesis_does_not_panic() {
        let mut c = Committer::default();
        c.update(&hyp("a b c d e f g h i j", false));
        assert_eq!(c.update(&hyp("a b", true)), None);
    }
}
