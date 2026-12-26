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
//! A voice that changes speech directly has a worker of its own instead
//! ([`crate::live`]); see [`Pipeline`].
//!
//! A phrase is spoken once the speaker pauses, so recognition and the voice
//! both get whole sentences to work with. Long answers are synthesized
//! sentence by sentence, so the first one starts without waiting for the
//! rest.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _, Result};
use sherpa_onnx::LinearResampler;

use crate::audio::PipelineIo;
use crate::live::{self, LiveVoice};
use crate::models::{stt_installed, voice_installed};
use crate::reference;
use crate::stt::{PhraseListener, SpeechToText, Transcriber, DEFAULT_PAUSE_SECS};
use crate::tts::{default_reference, Melody, ReferenceClip, VoiceBackend, VoiceModel, VoiceParams};
use crate::SAMPLE_RATE;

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
    /// A phrase or preview could not be spoken (an online voice may be
    /// unreachable); the voice stays.
    SpeakFailed(String),
    /// A phrase could not be translated, and was spoken as it was said.
    TranslateFailed(String),
    /// The graphics card cannot speak; the processor does from now on.
    GraphicsFailed(String),
    /// The phrase in progress changed. Empty while words are still being
    /// recognized.
    Partial(String),
    /// The speaker started (true) or finished (false) a phrase.
    Hearing(bool),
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
    /// How long a live voice takes from the microphone to the listener.
    Delay(Duration),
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
        /// When the words were said (or typed).
        heard_at: Instant,
        /// How it was said, if it was said.
        melody: Option<Arc<Melody>>,
        /// Typed text is spoken even while the real voice is selected.
        typed: bool,
    },
    /// Words that will be spoken if the pause after them lasts.
    Guess {
        text: String,
        melody: Option<Arc<Melody>>,
        fate: Arc<Fate>,
    },
    /// Switch to another voice.
    SetVoice(VoiceSelection),
    /// Synthesize a sample with some voice, for the user only.
    Preview { text: String, voice: VoiceSelection },
}

/// Whether a guess turned out right. The pause that ends a phrase is long
/// enough to make the beginning of the answer meanwhile, so it can be heard
/// the moment the pause is over.
#[derive(Default)]
struct Fate {
    /// Set once the phrase is complete: when its last word was said.
    heard_at: OnceLock<Instant>,
    /// The speaker went on talking.
    wrong: AtomicBool,
}

/// The listening side of a guess; without a word from it, the guess is wrong.
struct Guess {
    text: String,
    fate: Arc<Fate>,
}

impl Guess {
    fn right(self, heard_at: Instant) {
        let _ = self.fate.heard_at.set(heard_at);
    }
}

impl Drop for Guess {
    fn drop(&mut self) {
        if self.fate.heard_at.get().is_none() {
            self.fate.wrong.store(true, Ordering::Relaxed);
        }
    }
}

/// The microphone and virtual-microphone queues, handed between the
/// workers as the kind of voice changes: each takes the ends it needs while
/// its kind is in use, and puts them back when it is not.
#[derive(Default)]
pub(crate) struct Ends {
    mic: Mutex<Option<rtrb::Consumer<f32>>>,
    voice: Mutex<Option<rtrb::Producer<f32>>>,
}

impl Ends {
    fn new(io: PipelineIo) -> Self {
        Self {
            mic: Mutex::new(Some(io.mic)),
            voice: Mutex::new(Some(io.voice)),
        }
    }

    pub(crate) fn take_mic(&self) -> Option<rtrb::Consumer<f32>> {
        self.mic.lock().ok()?.take()
    }

    pub(crate) fn put_mic(&self, mic: rtrb::Consumer<f32>) {
        if let Ok(mut slot) = self.mic.lock() {
            *slot = Some(mic);
        }
    }

    pub(crate) fn take_voice(&self) -> Option<rtrb::Producer<f32>> {
        self.voice.lock().ok()?.take()
    }

    pub(crate) fn put_voice(&self, voice: rtrb::Producer<f32>) {
        if let Ok(mut slot) = self.voice.lock() {
            *slot = Some(voice);
        }
    }

    /// Both, once every worker has given them back.
    fn into_io(self) -> Option<PipelineIo> {
        Some(PipelineIo {
            mic: self.mic.into_inner().ok()??,
            voice: self.voice.into_inner().ok()??,
        })
    }
}

/// Workers started when their kind of voice is first used.
#[derive(Default)]
struct Workers {
    listen: Option<JoinHandle<()>>,
    speak: Option<JoinHandle<()>>,
    /// For a voice that changes speech directly.
    live: Option<(JoinHandle<()>, mpsc::Sender<LiveVoice>)>,
    /// For the speaker, until it starts.
    jobs: Option<mpsc::Receiver<Job>>,
}

/// Handle to the running pipeline. Dropping it stops the workers.
///
/// Both kinds of voice can be loaded at once: speech recognition with a
/// voice that speaks words, and a voice that changes speech directly
/// ([`crate::live`]). Only one is in use; switching between them keeps the
/// other loaded, so switching back is quick.
pub struct Pipeline {
    models_root: PathBuf,
    stop: Arc<AtomicBool>,
    speaking: Arc<AtomicBool>,
    /// Whether the voice in use changes speech directly.
    live: Arc<AtomicBool>,
    pause_ms: Arc<AtomicU32>,
    ends: Arc<Ends>,
    recognizer: Arc<SharedTranscriber>,
    workers: Mutex<Workers>,
    events: mpsc::Receiver<PipelineEvent>,
    events_tx: mpsc::Sender<PipelineEvent>,
    jobs: mpsc::Sender<Job>,
}

impl Pipeline {
    fn new(io: PipelineIo, models_root: &Path, live: bool) -> Self {
        let (events_tx, events) = mpsc::channel();
        let (jobs, jobs_rx) = mpsc::channel::<Job>();
        Self {
            models_root: models_root.to_path_buf(),
            stop: Arc::default(),
            speaking: Arc::default(),
            live: Arc::new(AtomicBool::new(live)),
            pause_ms: Arc::new(AtomicU32::new((DEFAULT_PAUSE_SECS * 1000.0) as u32)),
            ends: Arc::new(Ends::new(io)),
            recognizer: Arc::new(SharedTranscriber {
                models_root: models_root.to_path_buf(),
                threads: worker_threads(),
                loaded: OnceLock::new(),
                words: Mutex::default(),
            }),
            workers: Mutex::new(Workers {
                jobs: Some(jobs_rx),
                ..Workers::default()
            }),
            events,
            events_tx,
            jobs,
        }
    }

    /// Starts the workers with models from `models_root` (see
    /// [`crate::models::models_dir`]). Model loading happens on the worker
    /// threads, so this returns immediately; wait for
    /// [`PipelineEvent::Ready`] and [`PipelineEvent::VoiceReady`].
    pub fn start(io: PipelineIo, models_root: &Path, voice: VoiceSelection) -> Result<Self> {
        if !stt_installed(models_root) {
            bail!("speech models not found in {}", models_root.display());
        }
        let pipeline = Self::new(io, models_root, false);
        pipeline.start_words(voice)?;
        Ok(pipeline)
    }

    /// Starts with a voice that changes speech while it is spoken. Speech
    /// recognition is not loaded until a voice needs it.
    pub fn start_live(io: PipelineIo, models_root: &Path, voice: LiveVoice) -> Result<Self> {
        let pipeline = Self::new(io, models_root, true);
        pipeline.start_live_voice(voice)?;
        Ok(pipeline)
    }

    /// Starts listening and speaking, if they are not running yet, and
    /// gives them `voice`.
    fn start_words(&self, voice: VoiceSelection) -> Result<()> {
        let mut workers = self.workers.lock().expect("the workers");
        let speaker = self.start_speaker(&mut workers, voice.clone())?;
        if workers.listen.is_none() {
            workers.listen = Some(self.start_listener()?);
        }
        if !speaker {
            let _ = self.jobs.send(Job::SetVoice(voice));
        }
        Ok(())
    }

    /// Starts the speaking worker with `voice` unless it runs already;
    /// returns whether it was started.
    fn start_speaker(&self, workers: &mut Workers, voice: VoiceSelection) -> Result<bool> {
        let Some(jobs) = workers.jobs.take() else {
            return Ok(false);
        };
        let mut speaker = Speaker {
            models_root: self.models_root.clone(),
            threads: voice_threads(),
            backends: HashMap::new(),
            no_graphics: false,
            recognizer: self.recognizer.clone(),
            references: Vec::new(),
            selection: voice,
            ends: self.ends.clone(),
            out: None,
            live: self.live.clone(),
            stop: self.stop.clone(),
            speaking: self.speaking.clone(),
            events: self.events_tx.clone(),
            translator: crate::translate::Translator::new(),
        };
        let thread = std::thread::Builder::new()
            .name("transmogrify-speak".into())
            .spawn(move || {
                speaker.run(jobs);
                speaker.give_back();
            })
            .context("could not start the speaking thread")?;
        workers.speak = Some(thread);
        Ok(true)
    }

    fn start_listener(&self) -> Result<JoinHandle<()>> {
        let stop = self.stop.clone();
        let live = self.live.clone();
        let events = self.events_tx.clone();
        let jobs = self.jobs.clone();
        let recognizer = self.recognizer.clone();
        let pause_ms = self.pause_ms.clone();
        let speaking = self.speaking.clone();
        let ends = self.ends.clone();
        let root = self.models_root.clone();
        std::thread::Builder::new()
            .name("transmogrify-listen".into())
            .spawn(move || {
                let result = recognizer
                    .get()
                    .and_then(|transcriber| PhraseListener::load(&root, transcriber))
                    .and_then(|mut stt| {
                        while !stop.load(Ordering::Relaxed) {
                            if live.load(Ordering::Relaxed) {
                                std::thread::sleep(Duration::from_millis(10));
                                continue;
                            }
                            let Some(mut mic) = ends.take_mic() else {
                                std::thread::sleep(Duration::from_millis(2));
                                continue;
                            };
                            let result = listen_loop(
                                &mut stt, &mut mic, &stop, &live, &speaking, &pause_ms, &events,
                                &jobs,
                            );
                            ends.put_mic(mic);
                            result?;
                        }
                        Ok(())
                    });
                if let Err(err) = result {
                    let _ = events.send(PipelineEvent::Failed(format!("{err:#}")));
                }
            })
            .context("could not start the listening thread")
    }

    /// Starts the live worker with `voice`, or gives it `voice`.
    fn start_live_voice(&self, voice: LiveVoice) -> Result<()> {
        let mut workers = self.workers.lock().expect("the workers");
        if let Some((_, voices)) = &workers.live {
            let _ = voices.send(voice);
            return Ok(());
        }
        let (voices, voices_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("transmogrify-live".into())
            .spawn({
                let (stop, speaking, live) =
                    (self.stop.clone(), self.speaking.clone(), self.live.clone());
                let (root, ends, events) = (
                    self.models_root.clone(),
                    self.ends.clone(),
                    self.events_tx.clone(),
                );
                move || {
                    live::run(
                        &root, voice, &ends, &stop, &live, &speaking, &events, &voices_rx,
                    );
                }
            })
            .context("could not start the live voice")?;
        workers.live = Some((thread, voices));
        Ok(())
    }

    /// Whether the voice in use changes speech directly; see
    /// [`Pipeline::start_live`].
    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
    }

    /// Switches to a voice that changes speech directly. The voice that
    /// speaks words stays loaded. [`PipelineEvent::VoiceReady`] or
    /// [`PipelineEvent::VoiceFailed`] follows.
    pub fn set_live_voice(&self, voice: LiveVoice) {
        self.live.store(true, Ordering::Relaxed);
        if let Err(err) = self.start_live_voice(voice) {
            let _ = self
                .events_tx
                .send(PipelineEvent::Failed(format!("{err:#}")));
        }
    }

    /// Turns listening and speaking on or off. While off (the real voice is
    /// in use), speech is not recognized at all; typed text is still spoken.
    pub fn set_speaking(&self, speaking: bool) {
        self.speaking.store(speaking, Ordering::Relaxed);
    }

    /// Listens for these words: names, game terms and other words speech
    /// recognition would not know, written as they should be.
    pub fn listen_for(&self, words: Vec<String>) {
        self.recognizer.listen_for(words);
    }

    /// Sets how long a silence ends a phrase.
    pub fn set_pause(&self, seconds: f32) {
        self.pause_ms
            .store((seconds * 1000.0) as u32, Ordering::Relaxed);
    }

    /// Switches to another voice that speaks words, starting speech
    /// recognition if a live voice was in use until now. That one stays
    /// loaded. [`PipelineEvent::VoiceReady`] or
    /// [`PipelineEvent::VoiceFailed`] follows.
    pub fn set_voice(&self, voice: VoiceSelection) {
        self.live.store(false, Ordering::Relaxed);
        if let Err(err) = self.start_words(voice) {
            let _ = self
                .events_tx
                .send(PipelineEvent::Failed(format!("{err:#}")));
        }
    }

    /// Speaks typed text on the virtual microphone with the current voice.
    /// A live voice has no words to speak it with.
    pub fn say(&self, text: &str) {
        let text = text.trim();
        if !text.is_empty() && !self.is_live() {
            let _ = self.jobs.send(Job::Speak {
                text: text.to_string(),
                heard_at: Instant::now(),
                melody: None,
                typed: true,
            });
        }
    }

    /// Synthesizes `text` with `voice` without touching the virtual
    /// microphone. The audio arrives as [`PipelineEvent::Preview`]. This
    /// works while a live voice is in use, too.
    pub fn preview(&self, text: &str, voice: VoiceSelection) {
        let started = {
            let mut workers = self.workers.lock().expect("the workers");
            self.start_speaker(&mut workers, voice.clone())
        };
        if let Err(err) = started {
            let _ = self
                .events_tx
                .send(PipelineEvent::SpeakFailed(format!("{err:#}")));
            return;
        }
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

impl Pipeline {
    /// Stops the workers, frees their models and returns the queue ends for
    /// another pipeline. Waits for a model that is being loaded.
    pub fn finish(&mut self) -> Option<PipelineIo> {
        self.stop.store(true, Ordering::Relaxed);
        let workers = std::mem::take(&mut *self.workers.lock().ok()?);
        let threads = [workers.listen, workers.speak, workers.live.map(|(t, _)| t)];
        for thread in threads.into_iter().flatten() {
            let _ = thread.join();
        }
        let ends = std::mem::take(&mut self.ends);
        Arc::into_inner(ends)?.into_io()
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Threads for the voice: it runs in short bursts while someone waits for
/// it, so it may use more.
fn voice_threads() -> i32 {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 8) as i32
}

/// Threads per model: half the cores, between 1 and 4, leaving room for a
/// game.
fn worker_threads() -> i32 {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 4) as i32
}

/// The recognizer, loaded once and used by both workers: for the microphone
/// and for writing down what voice samples say.
struct SharedTranscriber {
    models_root: PathBuf,
    threads: i32,
    loaded: OnceLock<Result<Arc<Transcriber>, String>>,
    /// Words to listen for, given to it once it is loaded.
    words: Mutex<Vec<String>>,
}

impl SharedTranscriber {
    /// Waits for the other worker if it is already loading.
    fn get(&self) -> Result<Arc<Transcriber>> {
        let transcriber = self
            .loaded
            .get_or_init(|| {
                let transcriber = Transcriber::load(&self.models_root, self.threads)
                    .map_err(|err| format!("{err:#}"))?;
                Ok(Arc::new(transcriber))
            })
            .clone()
            .map_err(anyhow::Error::msg)?;
        self.apply_words(&transcriber);
        Ok(transcriber)
    }

    fn apply_words(&self, transcriber: &Transcriber) {
        let words = self.words.lock().expect("the words").clone();
        if let Err(err) = transcriber.listen_for(&words) {
            log::warn!("could not listen for the words: {err:#}");
        }
    }

    /// Listens for `words` from now on, or once it is loaded.
    fn listen_for(self: &Arc<Self>, words: Vec<String>) {
        *self.words.lock().expect("the words") = words;
        if let Some(Ok(transcriber)) = self.loaded.get() {
            let (shared, transcriber) = (self.clone(), transcriber.clone());
            // Loading the model again takes a few seconds.
            let _ = std::thread::Builder::new()
                .name("transmogrify-words".into())
                .spawn(move || shared.apply_words(&transcriber));
        }
    }
}

/// Listens until `stop` is set, or a live voice is used instead (`live`).
#[allow(clippy::too_many_arguments)]
fn listen_loop(
    stt: &mut impl SpeechToText,
    mic: &mut rtrb::Consumer<f32>,
    stop: &AtomicBool,
    live: &AtomicBool,
    speaking: &AtomicBool,
    pause_ms: &AtomicU32,
    events: &mpsc::Sender<PipelineEvent>,
    jobs: &mpsc::Sender<Job>,
) -> Result<()> {
    // Feed the recognizer 20 ms at a time.
    const CHUNK: usize = SAMPLE_RATE as usize / 50;
    let mut buffer = Vec::with_capacity(CHUNK * 8);
    let mut hearing = false;
    let mut listening = false;
    let mut guess: Option<Guess> = None;
    // What was said while nobody listened is old by now.
    let stale = mic.slots();
    if let Ok(chunk) = mic.read_chunk(stale) {
        chunk.commit_all();
    }
    let _ = events.send(PipelineEvent::Ready);

    while !stop.load(Ordering::Relaxed) {
        if live.load(Ordering::Relaxed) {
            // Another voice listens now; forget what was half heard.
            stt.reset();
            let _ = events.send(PipelineEvent::Partial(String::new()));
            if hearing {
                let _ = events.send(PipelineEvent::Hearing(false));
            }
            return Ok(());
        }
        let available = mic.slots();
        if available < CHUNK {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        buffer.clear();
        if let Ok(chunk) = mic.read_chunk(available) {
            buffer.extend(chunk);
        }

        if !speaking.load(Ordering::Relaxed) {
            // The real voice is in use: what was said is nobody's business.
            guess = None;
            if std::mem::take(&mut listening) {
                stt.reset();
                let _ = events.send(PipelineEvent::Partial(String::new()));
                if std::mem::take(&mut hearing) {
                    let _ = events.send(PipelineEvent::Hearing(false));
                }
            }
            continue;
        }
        listening = true;

        stt.set_pause(pause_ms.load(Ordering::Relaxed) as f32 / 1000.0);
        for hypothesis in stt.accept(SAMPLE_RATE, &buffer) {
            let started = !hearing;
            if hearing == hypothesis.is_final {
                hearing = !hypothesis.is_final;
                let _ = events.send(PipelineEvent::Hearing(hearing));
            }
            if !hypothesis.is_final {
                guess = None;
                if !hypothesis.text.is_empty() {
                    let fate = Arc::new(Fate::default());
                    guess = Some(Guess {
                        text: hypothesis.text.clone(),
                        fate: fate.clone(),
                    });
                    let text = hypothesis.text.clone();
                    let melody = hypothesis.melody.clone();
                    if jobs.send(Job::Guess { text, melody, fate }).is_err() {
                        return Ok(());
                    }
                }
                // Words stay visible when the speaker goes on.
                if started || !hypothesis.text.is_empty() {
                    let _ = events.send(PipelineEvent::Partial(hypothesis.text));
                }
                continue;
            }
            let guess = guess.take().filter(|guess| guess.text == hypothesis.text);
            let _ = events.send(PipelineEvent::Partial(String::new()));
            // Recognizing takes a moment; the source may have changed.
            if hypothesis.text.is_empty() || !speaking.load(Ordering::Relaxed) {
                continue;
            }
            // Audio that arrived while recognizing is part of the delay.
            let behind =
                hypothesis.seconds_since_last_word + mic.slots() as f32 / SAMPLE_RATE as f32;
            let heard_at = Instant::now()
                .checked_sub(Duration::from_secs_f32(behind))
                .unwrap_or_else(Instant::now);
            let _ = events.send(PipelineEvent::Committed(hypothesis.text.clone()));
            if let Some(guess) = guess {
                guess.right(heard_at);
                continue;
            }
            let job = Job::Speak {
                text: hypothesis.text,
                heard_at,
                melody: hypothesis.melody,
                typed: false,
            };
            if jobs.send(job).is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Makes sure the text ends like a sentence, so the voice does not trail
/// off (typed text often has no full stop).
fn punctuate(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() || text.ends_with(['.', '!', '?', ',', ';', ':', '…']) {
        return text.to_string();
    }
    format!("{text}.")
}

/// Splits text into sentences. Very short ones stay with their neighbour:
/// voices need a few words to find their tone.
fn sentences(text: &str) -> Vec<String> {
    const MIN_WORDS: usize = 4;
    let mut out: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        current.push(word);
        if word.ends_with(['.', '!', '?', '…']) && current.len() >= MIN_WORDS {
            out.push(current.join(" "));
            current.clear();
        }
    }
    if !current.is_empty() {
        let rest = current.join(" ");
        match out.last_mut() {
            Some(last) if current.len() < MIN_WORDS => {
                last.push(' ');
                last.push_str(&rest);
            }
            _ => out.push(rest),
        }
    }
    out
}

/// The speaking worker: owns the loaded voice models and the output queue.
struct Speaker {
    models_root: PathBuf,
    threads: i32,
    /// Loaded models stay in memory so switching back is instant.
    backends: HashMap<(VoiceModel, bool), Box<dyn VoiceBackend>>,
    /// Qwen3-TTS failed, so ZipVoice takes over.
    no_graphics: bool,
    recognizer: Arc<SharedTranscriber>,
    /// Samples as given and as prepared for cloning, most recent last.
    references: Vec<(Option<Arc<ReferenceClip>>, Arc<ReferenceClip>)>,
    selection: VoiceSelection,
    ends: Arc<Ends>,
    /// The virtual microphone, while no live voice is in use.
    out: Option<rtrb::Producer<f32>>,
    live: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    speaking: Arc<AtomicBool>,
    events: mpsc::Sender<PipelineEvent>,
    translator: crate::translate::Translator,
}

impl Speaker {
    fn run(&mut self, jobs: mpsc::Receiver<Job>) {
        self.announce_voice();
        while !self.stop.load(Ordering::Relaxed) {
            if self.live.load(Ordering::Relaxed) {
                self.give_back();
            }
            let job = match jobs.recv_timeout(Duration::from_millis(100)) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            match job {
                Job::SetVoice(selection) => {
                    self.selection = selection;
                    // Its keys may have changed.
                    self.translator.forget_keys();
                    if self.selection.model != VoiceModel::Qwen {
                        // Give the graphics memory back; it loads quickly.
                        self.backends.retain(|key, _| key.0 != VoiceModel::Qwen);
                    }
                    self.announce_voice();
                }
                Job::Speak {
                    text,
                    heard_at,
                    melody,
                    typed,
                } => {
                    if typed || self.speaking.load(Ordering::Relaxed) {
                        let fate = Fate::default();
                        let _ = fate.heard_at.set(heard_at);
                        self.answer(&text, melody, typed, &fate);
                    }
                }
                Job::Guess { text, melody, fate } => {
                    if self.possible(self.selection.clone()).model != VoiceModel::Qwen {
                        // The others cannot be interrupted, so wait first.
                        while fate.heard_at.get().is_none() {
                            if self.gone(&fate) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                    if !self.gone(&fate) {
                        self.answer(&text, melody, false, &fate);
                    }
                }
                Job::Preview { text, voice } => {
                    let text = self.translated(&text, &voice);
                    let mut all = Vec::new();
                    let result = self.speak(&text, &voice, &mut |_, samples| {
                        all.extend_from_slice(samples);
                        true
                    });
                    let event = match result {
                        Ok(_) => PipelineEvent::Preview(all),
                        Err(err) => PipelineEvent::SpeakFailed(format!("{err:#}")),
                    };
                    let _ = self.events.send(event);
                }
            }
        }
    }

    /// Gives the virtual microphone back, for a live voice.
    fn give_back(&mut self) {
        if let Some(out) = self.out.take() {
            self.ends.put_voice(out);
        }
    }

    /// Whether a guess will never be spoken.
    fn gone(&self, fate: &Fate) -> bool {
        self.stop.load(Ordering::Relaxed) || fate.wrong.load(Ordering::Relaxed)
    }

    /// Speaks a phrase, sentence by sentence. The sound is held back until
    /// `fate` says that the phrase is over, and dropped if it was not.
    fn answer(&mut self, text: &str, melody: Option<Arc<Melody>>, typed: bool, fate: &Fate) {
        let mut selection = self.selection.clone();
        let text = &self.translated(text, &selection);
        if self.gone(fate) {
            return;
        }
        // A voice that follows how it was said needs all of it at once.
        let whole = selection.params.voicebank.is_some();
        selection.params.melody = melody.filter(|_| whole);
        let started = Instant::now();
        let mut held: Vec<f32> = Vec::new();
        let mut first_sound: Option<Duration> = None;
        let mut first = true;
        // Plays what was held back as soon as that is allowed. Returns false
        // if there is no point in making more.
        let mut release = |speaker: &mut Self, held: &mut Vec<f32>| -> bool {
            if held.is_empty() {
                return !speaker.gone(fate);
            }
            let synthesis = *first_sound.get_or_insert_with(|| started.elapsed());
            let Some(heard_at) = fate.heard_at.get() else {
                return !speaker.gone(fate);
            };
            if std::mem::take(&mut first) {
                let latency = heard_at.elapsed();
                log::info!(
                    "answered after {} ms; the voice took {} ms to start",
                    latency.as_millis(),
                    synthesis.as_millis()
                );
                let _ = speaker.events.send(PipelineEvent::Spoke {
                    text: text.to_string(),
                    latency,
                    synthesis,
                });
            }
            speaker.play(&std::mem::take(held), typed)
        };
        let lines = if whole {
            vec![text.to_string()]
        } else {
            sentences(&punctuate(text))
        };
        for line in lines {
            let result = self.speak(&line, &selection, &mut |speaker, samples| {
                held.extend_from_slice(samples);
                release(speaker, &mut held)
            });
            match result {
                Ok(true) => {}
                Ok(false) => return,
                Err(err) => {
                    log::warn!("could not speak “{line}”: {err:#}");
                    let _ = self
                        .events
                        .send(PipelineEvent::SpeakFailed(format!("{err:#}")));
                    // The rest would most likely fail the same way.
                    break;
                }
            }
        }
        // All of it may have been made before the pause was over.
        while fate.heard_at.get().is_none() && !self.gone(fate) {
            std::thread::sleep(Duration::from_millis(2));
        }
        release(self, &mut held);
    }

    /// `text` in the voice's language, or as it is if that fails.
    fn translated(&mut self, text: &str, selection: &VoiceSelection) -> String {
        let Some(translation) = selection.params.translate.clone() else {
            return text.to_string();
        };
        match self.translator.translate(text, &translation) {
            Ok(done) if !done.is_empty() => {
                log::info!("translated “{text}” as “{done}”");
                done
            }
            Ok(_) => text.to_string(),
            Err(err) => {
                log::warn!("could not translate “{text}”: {err:#}");
                // A key may have been fixed since.
                self.translator.forget_keys();
                let _ = self
                    .events
                    .send(PipelineEvent::TranslateFailed(format!("{err:#}")));
                text.to_string()
            }
        }
    }

    /// Loads the selected voice and reports whether it is usable.
    fn announce_voice(&mut self) {
        let selection = self.selection.clone();
        let mut ready = self.ready(selection.clone());
        if let (Err(err), VoiceModel::Qwen) = (&ready, selection.model) {
            let err = format!("{err:#}");
            self.give_up_graphics(err);
            ready = self.ready(selection);
        }
        let event = match ready {
            Ok(()) => PipelineEvent::VoiceReady,
            Err(err) => PipelineEvent::VoiceFailed(format!("{err:#}")),
        };
        // While a live voice is in use, this one is not the app's concern.
        if !self.live.load(Ordering::Relaxed) {
            let _ = self.events.send(event);
        } else if let PipelineEvent::VoiceFailed(message) = event {
            log::warn!("the waiting voice could not be loaded: {message}");
        }
    }

    /// Loads what `selection` needs; preparing the sample now keeps the
    /// first phrase fast.
    fn ready(&mut self, selection: VoiceSelection) -> Result<()> {
        let selection = self.possible(selection);
        self.backend(selection.model, selection.params.light)?;
        let params = self.prepared(&selection)?;
        self.backend(selection.model, params.light)?
            .prepare(&params)
    }

    /// `selection`, or the same voice spoken by the processor if the
    /// graphics card cannot.
    fn possible(&self, mut selection: VoiceSelection) -> VoiceSelection {
        if selection.model == VoiceModel::Qwen && self.no_graphics {
            selection.model = VoiceModel::Zip;
        }
        selection
    }

    fn give_up_graphics(&mut self, err: String) {
        if !std::mem::replace(&mut self.no_graphics, true) {
            self.backends.retain(|key, _| key.0 != VoiceModel::Qwen);
            let _ = self.events.send(PipelineEvent::GraphicsFailed(err));
        }
    }

    fn backend(&mut self, model: VoiceModel, light: bool) -> Result<&mut dyn VoiceBackend> {
        if !self.backends.contains_key(&(model, light)) {
            if !voice_installed(&self.models_root, model) {
                bail!("voice model not installed: {}", model.id());
            }
            let backend = model.load(&self.models_root, self.threads, light)?;
            self.backends.insert((model, light), backend);
        }
        Ok(self
            .backends
            .get_mut(&(model, light))
            .expect("inserted above")
            .as_mut())
    }

    /// The voice settings with the sample ready for cloning: trimmed to its
    /// best part and transcribed, if the model needs that.
    fn prepared(&mut self, selection: &VoiceSelection) -> Result<VoiceParams> {
        let mut params = selection.params.clone();
        let done = params.reference.as_ref().is_some_and(|r| r.text.is_some());
        if !selection.model.needs_transcript() || done {
            return Ok(params);
        }
        let known =
            self.references
                .iter()
                .find(|(original, _)| match (original, &params.reference) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                    (None, None) => true,
                    _ => false,
                });
        let ready = match known {
            Some((_, ready)) => ready.clone(),
            None => {
                let clip = match &params.reference {
                    Some(clip) => clip.clone(),
                    None => Arc::new(default_reference(&self.models_root)?),
                };
                let transcriber = self.recognizer.get()?;
                let ready = Arc::new(reference::prepare(&clip, &self.models_root, &transcriber)?);
                if self.references.len() >= 16 {
                    self.references.remove(0);
                }
                self.references
                    .push((params.reference.take(), ready.clone()));
                ready
            }
        };
        params.reference = Some(ready);
        Ok(params)
    }

    /// Speaks `text` and hands the audio to `sink` at the pipeline sample
    /// rate, as it is made. Returns false if `sink` had enough.
    fn speak(
        &mut self,
        text: &str,
        selection: &VoiceSelection,
        sink: &mut dyn FnMut(&mut Self, &[f32]) -> bool,
    ) -> Result<bool> {
        let mut heard = false;
        let selection = self.possible(selection.clone());
        let result = self.speak_with(text, &selection, &mut |speaker, samples| {
            heard = true;
            sink(speaker, samples)
        });
        match result {
            Err(err) if selection.model == VoiceModel::Qwen => {
                self.give_up_graphics(format!("{err:#}"));
                if heard {
                    // Do not say the beginning twice.
                    return Err(err);
                }
                let selection = self.possible(selection);
                self.speak_with(text, &selection, sink)
            }
            result => result,
        }
    }

    fn speak_with(
        &mut self,
        text: &str,
        selection: &VoiceSelection,
        sink: &mut dyn FnMut(&mut Self, &[f32]) -> bool,
    ) -> Result<bool> {
        let params = self.prepared(selection)?;
        let rate = self.backend(selection.model, params.light)?.sample_rate();
        let resampler = LinearResampler::create(rate as i32, SAMPLE_RATE as i32)
            .context("could not create the output resampler")?;
        // Out of the map while it speaks, so that `sink` can use the rest.
        let key = (selection.model, params.light);
        let mut backend = self.backends.remove(&key).context("no voice model")?;
        let mut wanted = true;
        let result = if params.pitch.abs() >= 0.01 {
            // The pitch is moved a sentence at a time.
            let mut said = Vec::new();
            let result = backend.stream(text, &params, &mut |samples| {
                said.extend_from_slice(samples);
                true
            });
            if result.is_ok() {
                let moved = crate::utau::render::repitch(&said, rate, params.pitch);
                wanted = sink(self, &resampler.resample(&moved, false));
            }
            result
        } else {
            backend.stream(text, &params, &mut |samples| {
                wanted = if samples.is_empty() {
                    // Nothing new, but the sink may want to play or stop.
                    sink(self, &[])
                } else {
                    sink(self, &resampler.resample(samples, false))
                };
                wanted
            })
        };
        self.backends.insert(key, backend);
        result?;
        // A little silence pushes the last samples out.
        Ok(wanted && sink(self, &resampler.resample(&[0.0; 64], true)))
    }

    /// Queues audio for the virtual microphone, waiting whenever the queue
    /// is full. Recognized speech is abandoned if the user switches back
    /// to their real voice; typed text always finishes.
    /// Returns false if it was abandoned.
    fn play(&mut self, samples: &[f32], typed: bool) -> bool {
        let mut rest = samples;
        while !rest.is_empty() {
            if self.stop.load(Ordering::Relaxed)
                || (!typed && !self.speaking.load(Ordering::Relaxed))
            {
                return false;
            }
            if self.live.load(Ordering::Relaxed) {
                // A live voice took over; it needs the virtual microphone.
                self.give_back();
                return false;
            }
            if self.out.is_none() {
                self.out = self.ends.take_voice();
            }
            let Some(out) = self.out.as_mut() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            let room = out.slots().min(rest.len());
            if room == 0 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if let Ok(mut chunk) = out.write_chunk(room) {
                let (first, second) = chunk.as_mut_slices();
                first.copy_from_slice(&rest[..first.len()]);
                second.copy_from_slice(&rest[first.len()..room]);
                chunk.commit_all();
            }
            rest = &rest[room..];
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_gets_a_full_stop() {
        assert_eq!(punctuate("hello there"), "hello there.");
        assert_eq!(punctuate("really?"), "really?");
        assert_eq!(punctuate("  "), "");
    }

    #[test]
    fn long_text_is_spoken_sentence_by_sentence() {
        assert_eq!(
            sentences("Wait. What are you doing? I think we should go now. Okay?"),
            [
                "Wait. What are you doing?",
                "I think we should go now. Okay?"
            ]
        );
        assert_eq!(sentences("Yeah."), ["Yeah."]);
        assert_eq!(sentences("no full stop at all"), ["no full stop at all"]);
        assert!(sentences("").is_empty());
    }
}
