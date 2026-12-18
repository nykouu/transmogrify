//! PipeWire audio engine.
//!
//! Captures the microphone, passes it through the processing chain and publishes a virtual
//! microphone ("Transmogrify Mic") that other applications can select. It
//! carries either the processed real voice or synthesized speech.
//!
//! One thread runs a PipeWire main loop with the streams; another cleans the
//! captured audio and hands it to everything that uses it:
//!
//! ```text
//! microphone ──▶ capture stream ──▶ [process thread] ─┬▶ source stream ──▶ "Transmogrify Mic"
//!                                                   ├▶ speech recognition
//!                                                   └▶ recorder
//! ```
//!
//! Both `process` callbacks run on PipeWire's realtime thread, so they never
//! allocate, lock or block: samples cross through a lock-free ring buffer and
//! state is shared with the UI through atomics.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{anyhow, Context as _, Result};
use pipewire as pw;
use pw::metadata::{Metadata, MetadataListener};
use pw::properties::properties;
use pw::registry::GlobalObject;
use pw::spa;
use pw::spa::pod::Pod;
use pw::stream::{StreamBox, StreamFlags, StreamRc, StreamState};
use pw::types::ObjectType;

use crate::chain::{Chain, ChainCommand, ChainConfig, ChainEvent, Levels, StageLevels};
use crate::microphone::{Devices, Source, Wake, Wanted, Watch};
use crate::pipeline::Pipeline;
use crate::sounds::{self, Player, SoundCommand, SoundEvent};
use crate::SAMPLE_RATE;

const F32_SIZE: usize = std::mem::size_of::<f32>();

/// Ring buffer capacity in samples (0.5 s). Far more than is ever queued in
/// steady state; see `MAX_QUEUED` for the latency bound.
const RING_CAPACITY: usize = SAMPLE_RATE as usize / 2;

/// If more than this many samples are waiting after a cycle has been served
/// (about 40 ms), the oldest ones are dropped so delay cannot build up.
const MAX_QUEUED: usize = SAMPLE_RATE as usize / 25;

/// Capacity of the tap that feeds microphone audio to speech recognition
/// (20 s; recognizing a long phrase on a slow computer can take a while. If
/// it falls further behind than that, audio is skipped).
const TAP_CAPACITY: usize = SAMPLE_RATE as usize * 20;

/// Queue of captured audio waiting to be cleaned (2 s).
const RAW_CAPACITY: usize = SAMPLE_RATE as usize * 2;

/// Capacity of the queue of synthesized speech waiting to be played (5 s).
/// The voice thread waits when it is full.
const VOICE_CAPACITY: usize = SAMPLE_RATE as usize * 5;

/// Longest clip the built-in recorder keeps (30 s).
const RECORD_CAPACITY: usize = SAMPLE_RATE as usize * 30;

/// Queue of audio waiting to be played on the user's own speakers (2 s).
const MONITOR_CAPACITY: usize = SAMPLE_RATE as usize * 2;

/// Queue for previews played on the user's speakers only (30 s).
const PREVIEW_CAPACITY: usize = SAMPLE_RATE as usize * 30;

/// How long after monitored speech the microphone stays ignored (0.3 s).
const ECHO_HOLD: u32 = SAMPLE_RATE * 3 / 10;

/// PipeWire link group shared by our two streams (see the capture stream).
const LINK_GROUP: &str = "transmogrify";

/// Settings for the audio engine.
#[derive(Debug, Clone)]
pub struct AudioConfig {
    /// PipeWire node name of the virtual microphone (no spaces).
    pub mic_node_name: String,
    /// Name other applications show for the virtual microphone.
    pub mic_description: String,
    /// The microphone to use instead of the system default.
    pub input: Wanted,
    /// Capture from this PipeWire node (name or serial) no matter what, for
    /// testing.
    pub input_target: Option<String>,
    /// The filters and plugins to start with; see
    /// [`AudioEngine::chain_command`].
    pub processing: ChainConfig,
    /// Folder with the models some filters need.
    pub models_root: std::path::PathBuf,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            mic_node_name: "transmogrify_mic".into(),
            mic_description: "Transmogrify Mic".into(),
            input: Wanted::default(),
            input_target: None,
            processing: ChainConfig::default(),
            models_root: crate::models::models_dir(),
        }
    }
}

/// Connection state of one of the engine's streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkState {
    /// Not connected to PipeWire (yet).
    Disconnected = 0,
    /// Negotiating with PipeWire.
    Connecting = 1,
    /// Connected, but no audio is flowing (for the virtual mic this means no
    /// application is recording from it).
    Idle = 2,
    /// Audio is flowing.
    Streaming = 3,
    /// PipeWire reported an error for this stream.
    Error = 4,
}

impl LinkState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Connecting,
            2 => Self::Idle,
            3 => Self::Streaming,
            4 => Self::Error,
            _ => Self::Disconnected,
        }
    }

    fn from_stream(state: &StreamState) -> Self {
        match state {
            StreamState::Error(_) => Self::Error,
            StreamState::Unconnected => Self::Disconnected,
            StreamState::Connecting => Self::Connecting,
            StreamState::Paused => Self::Idle,
            StreamState::Streaming => Self::Streaming,
        }
    }
}

/// What the virtual microphone carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OutputSource {
    /// The real microphone, passed straight through.
    Passthrough = 0,
    /// Synthesized speech from the voice pipeline.
    Voice = 1,
}

/// The audio ends of the voice pipeline: microphone samples come out of
/// `mic`, synthesized speech goes into `voice`. Both are mono `f32` at
/// [`SAMPLE_RATE`](crate::SAMPLE_RATE).
pub struct PipelineIo {
    pub mic: rtrb::Consumer<f32>,
    pub voice: rtrb::Producer<f32>,
}

/// State shared between the realtime callbacks and the rest of the app.
#[derive(Default)]
struct Shared {
    /// Tells the process thread to stop.
    stopping: AtomicBool,
    /// Loudest processed sample, whatever the virtual microphone carries.
    processed_peak: AtomicU32,
    muted: AtomicBool,
    /// The microphone is shut (push-to-talk, key not held): the real voice
    /// and speech recognition hear silence; sounds and typed speech go on.
    mic_shut: AtomicBool,
    source: AtomicU8,
    /// Play synthesized speech on the user's own speakers too.
    monitoring: AtomicBool,
    /// The voice changes speech directly and needs all of it.
    live: AtomicBool,
    /// Play sounds on the user's own speakers even without monitoring.
    hear_sounds: AtomicBool,
    /// Ask the realtime thread to throw away queued synthesized speech.
    flush_voice: AtomicBool,
    /// Copy microphone audio into the recorder.
    recording: AtomicBool,
    /// Samples played since synthesized speech was last audible. While
    /// monitoring, speech recognition is paused until this passes
    /// `ECHO_HOLD`, so the microphone does not transcribe the speakers.
    since_voice: AtomicU32,
    input_peak: AtomicU32,
    output_peak: AtomicU32,
    /// Like `output_peak`, without the soundboard.
    voice_peak: AtomicU32,
    input_state: AtomicU8,
    /// Samples the microphone has sent; wraps around.
    captured: AtomicU32,
    /// The microphone in use has sent something else than zeros.
    heard: AtomicBool,
    /// Description of the microphone in use.
    input_name: Mutex<Option<String>>,
    output_state: AtomicU8,
    dropped_samples: AtomicU64,
}

/// Stores `peak` if it is louder than what is already there. The reader
/// resets the value when it takes it, so this is a peak-hold between reads.
fn raise_peak(slot: &AtomicU32, peak: f32) {
    if peak > f32::from_bits(slot.load(Ordering::Relaxed)) {
        slot.store(peak.to_bits(), Ordering::Relaxed);
    }
}

fn take_peak(slot: &AtomicU32) -> f32 {
    f32::from_bits(slot.swap(0f32.to_bits(), Ordering::Relaxed))
}

enum Command {
    Quit,
}

/// Handle to the running audio engine. Dropping it stops the streams and
/// removes the virtual microphone.
pub struct AudioEngine {
    shared: Arc<Shared>,
    commands: pw::channel::Sender<Command>,
    thread: Option<JoinHandle<()>>,
    processor: Option<JoinHandle<()>>,
    chain: mpsc::Sender<ChainCommand>,
    chain_events: Mutex<mpsc::Receiver<ChainEvent>>,
    levels: Levels,
    config: AudioConfig,
    pipeline_io: Arc<Mutex<Option<PipelineIo>>>,
    recorder: Mutex<rtrb::Consumer<f32>>,
    preview: Mutex<rtrb::Producer<f32>>,
    player: Player,
}

impl AudioEngine {
    /// Connects to PipeWire, starts capturing the microphone and creates the
    /// virtual microphone. Fails if PipeWire cannot be reached.
    pub fn start(config: AudioConfig) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        shared.since_voice.store(u32::MAX, Ordering::Relaxed);
        let (commands, command_rx) = pw::channel::channel::<Command>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let (tap_tx, tap_rx) = rtrb::RingBuffer::<f32>::new(TAP_CAPACITY);
        let (voice_tx, voice_rx) = rtrb::RingBuffer::<f32>::new(VOICE_CAPACITY);
        let (record_tx, record_rx) = rtrb::RingBuffer::<f32>::new(RECORD_CAPACITY);
        let (preview_tx, preview_rx) = rtrb::RingBuffer::<f32>::new(PREVIEW_CAPACITY);

        let (sounds_tx, sounds_rx) = rtrb::RingBuffer::<sounds::Pair>::new(sounds::QUEUE);
        let player = Player::start(sounds_tx)?;

        let (raw_tx, raw_rx) = rtrb::RingBuffer::<f32>::new(RAW_CAPACITY);
        let (real_tx, real_rx) = rtrb::RingBuffer::<f32>::new(RING_CAPACITY);

        let (chain, commands_rx) = mpsc::channel();
        let (chain_events_tx, chain_events) = mpsc::channel();
        let levels = Levels::default();
        let _ = chain.send(ChainCommand::Configure(config.processing.clone()));
        let processor = {
            let shared = shared.clone();
            let chain = Chain::new(&config.models_root, chain_events_tx, levels.clone());
            std::thread::Builder::new()
                .name("transmogrify-process".into())
                .spawn(move || {
                    process_loop(
                        &shared,
                        chain,
                        commands_rx,
                        raw_rx,
                        real_tx,
                        tap_tx,
                        record_tx,
                    )
                })
                .context("could not start the processing thread")?
        };

        let thread = {
            let shared = shared.clone();
            let config = config.clone();
            std::thread::Builder::new()
                .name("transmogrify-audio".into())
                .spawn(move || {
                    let rings = LoopRings {
                        raw: raw_tx,
                        real: real_rx,
                        voice: voice_rx,
                        preview: preview_rx,
                        sounds: sounds_rx,
                    };
                    run_loop(config, shared, command_rx, ready_tx, rings)
                })
                .context("could not start the audio thread")?
        };

        let stop_processor = |shared: &Shared, processor: JoinHandle<()>| {
            shared.stopping.store(true, Ordering::Relaxed);
            let _ = processor.join();
        };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                commands,
                thread: Some(thread),
                processor: Some(processor),
                chain,
                chain_events: Mutex::new(chain_events),
                levels,
                config,
                pipeline_io: Arc::new(Mutex::new(Some(PipelineIo {
                    mic: tap_rx,
                    voice: voice_tx,
                }))),
                recorder: Mutex::new(record_rx),
                preview: Mutex::new(preview_tx),
                player,
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                stop_processor(&shared, processor);
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                stop_processor(&shared, processor);
                Err(anyhow!("the audio thread stopped before it was ready"))
            }
        }
    }

    /// The configuration the engine was started with.
    pub fn config(&self) -> &AudioConfig {
        &self.config
    }

    /// Silences the virtual microphone (it keeps existing, it just carries
    /// silence).
    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    /// Opens or shuts the microphone, for push-to-talk. Unlike muting, what
    /// the voice says about words already heard, sounds and typed text still
    /// play.
    pub fn set_mic_open(&self, open: bool) {
        self.shared.mic_shut.store(!open, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    /// Chooses what the virtual microphone carries. Switching away from
    /// `Voice` discards synthesized speech that has not been played yet.
    pub fn set_source(&self, source: OutputSource) {
        self.shared.source.store(source as u8, Ordering::Relaxed);
        if source == OutputSource::Passthrough {
            self.shared.flush_voice.store(true, Ordering::Relaxed);
        }
    }

    /// Changes the processing chain or something in it.
    pub fn chain_command(&self, command: ChainCommand) {
        let _ = self.chain.send(command);
    }

    /// Next pending event of the processing chain, if any.
    pub fn poll_chain_event(&self) -> Option<ChainEvent> {
        self.chain_events.lock().ok()?.try_recv().ok()
    }

    /// Levels around a stage of the chain since the last call.
    pub fn take_stage_levels(&self, id: u32) -> StageLevels {
        self.levels
            .lock()
            .ok()
            .and_then(|mut levels| {
                let levels = levels.get_mut(&id)?;
                let current = *levels;
                levels.input = 0.0;
                Some(current)
            })
            .unwrap_or_default()
    }

    /// Loudest processed microphone sample since the last call.
    pub fn take_processed_peak(&self) -> f32 {
        take_peak(&self.shared.processed_peak)
    }

    /// Also plays synthesized speech on the user's own speakers.
    pub fn set_monitoring(&self, monitoring: bool) {
        self.shared.monitoring.store(monitoring, Ordering::Relaxed);
    }

    /// Tells whether the voice changes speech while it is spoken. The
    /// microphone then stays open while monitoring.
    pub fn set_live(&self, live: bool) {
        self.shared.live.store(live, Ordering::Relaxed);
    }

    pub fn is_monitoring(&self) -> bool {
        self.shared.monitoring.load(Ordering::Relaxed)
    }

    /// Plays or changes sounds and background music, which are mixed into the
    /// virtual microphone.
    pub fn sound_command(&self, command: SoundCommand) {
        self.player.command(command);
    }

    /// Next pending event of the soundboard, if any.
    pub fn poll_sound_event(&self) -> Option<SoundEvent> {
        self.player.poll_event()
    }

    /// Plays sounds (not music) on the user's own speakers even while not
    /// monitoring.
    pub fn set_hear_sounds(&self, hear: bool) {
        self.shared.hear_sounds.store(hear, Ordering::Relaxed);
    }

    /// Plays audio (mono, [`SAMPLE_RATE`](crate::SAMPLE_RATE)) on the user's
    /// speakers only; the virtual microphone does not carry it.
    pub fn play_preview(&self, samples: &[f32]) {
        if let Ok(mut preview) = self.preview.lock() {
            for &sample in samples {
                if preview.push(sample).is_err() {
                    break;
                }
            }
        }
    }

    /// Starts recording the microphone (up to 30 s), discarding any earlier
    /// take.
    pub fn start_recording(&self) {
        self.shared.recording.store(false, Ordering::Relaxed);
        if let Ok(mut recorder) = self.recorder.lock() {
            let stale = recorder.slots();
            if let Ok(chunk) = recorder.read_chunk(stale) {
                chunk.commit_all();
            }
        }
        self.shared.recording.store(true, Ordering::Relaxed);
    }

    pub fn is_recording(&self) -> bool {
        self.shared.recording.load(Ordering::Relaxed)
    }

    /// Stops recording and returns the take (mono,
    /// [`SAMPLE_RATE`](crate::SAMPLE_RATE)).
    pub fn stop_recording(&self) -> Vec<f32> {
        self.shared.recording.store(false, Ordering::Relaxed);
        let Ok(mut recorder) = self.recorder.lock() else {
            return Vec::new();
        };
        let available = recorder.slots();
        match recorder.read_chunk(available) {
            Ok(chunk) => chunk.into_iter().collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn source(&self) -> OutputSource {
        match self.shared.source.load(Ordering::Relaxed) {
            1 => OutputSource::Voice,
            _ => OutputSource::Passthrough,
        }
    }

    /// Stops a pipeline in the background, which frees its models, and takes
    /// the audio ends back for the next one.
    pub fn retire_pipeline(&self, mut pipeline: Pipeline) {
        let slot = self.pipeline_io.clone();
        std::thread::spawn(move || {
            let io = pipeline.finish();
            drop(pipeline);
            crate::memory::release();
            if let Ok(mut slot) = slot.lock() {
                *slot = io;
            }
        });
    }

    /// Hands out the audio ends for the voice pipeline. There is only one
    /// set: this returns `None` until the last pipeline has stopped.
    pub fn take_pipeline_io(&self) -> Option<PipelineIo> {
        self.pipeline_io.lock().ok()?.take()
    }

    /// Loudest microphone sample (0.0 to 1.0) since the last call.
    pub fn take_input_peak(&self) -> f32 {
        take_peak(&self.shared.input_peak)
    }

    /// Loudest sample sent to the virtual microphone since the last call.
    pub fn take_output_peak(&self) -> f32 {
        take_peak(&self.shared.output_peak)
    }

    /// Like [`take_output_peak`](Self::take_output_peak), for the voice alone.
    pub fn take_voice_peak(&self) -> f32 {
        take_peak(&self.shared.voice_peak)
    }

    /// State of the microphone capture.
    /// The microphone in use, as other apps call it.
    pub fn input_name(&self) -> Option<String> {
        let name = self.shared.input_name.lock().ok()?;
        name.clone()
    }

    pub fn input_state(&self) -> LinkState {
        LinkState::from_u8(self.shared.input_state.load(Ordering::Relaxed))
    }

    /// State of the virtual microphone. `Idle` means no application is
    /// recording from it.
    pub fn output_state(&self) -> LinkState {
        LinkState::from_u8(self.shared.output_state.load(Ordering::Relaxed))
    }

    /// Samples thrown away to keep the delay bounded (a rough health
    /// indicator; this should stay near zero).
    pub fn dropped_samples(&self) -> u64 {
        self.shared.dropped_samples.load(Ordering::Relaxed)
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.shared.stopping.store(true, Ordering::Relaxed);
        if let Some(processor) = self.processor.take() {
            let _ = processor.join();
        }
    }
}

/// How much the microphone opens or shuts per sample: 10 ms in all.
const MIC_FADE_STEP: f32 = 1.0 / 480.0;

/// Passes captured audio through the chain and on. Runs on its own thread
/// because models and plugins are too heavy for the realtime callbacks.
fn process_loop(
    shared: &Shared,
    mut chain: Chain,
    commands: mpsc::Receiver<ChainCommand>,
    mut raw: rtrb::Consumer<f32>,
    mut real: rtrb::Producer<f32>,
    mut tap: rtrb::Producer<f32>,
    mut record: rtrb::Producer<f32>,
) {
    let mut buffer = Vec::new();
    // How open the microphone is, moved gently to avoid clicks.
    let mut opening = 1.0f32;
    while !shared.stopping.load(Ordering::Relaxed) {
        while let Ok(command) = commands.try_recv() {
            chain.command(command);
        }
        let available = raw.slots();
        if available == 0 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            continue;
        }
        buffer.clear();
        if let Ok(chunk) = raw.read_chunk(available) {
            buffer.extend(chunk);
        }
        let recording = shared.recording.load(Ordering::Relaxed);
        // While our own speech plays on the speakers, feed silence to speech
        // recognition instead of the echo.
        let echoing = shared.monitoring.load(Ordering::Relaxed)
            && !shared.live.load(Ordering::Relaxed)
            && shared.since_voice.load(Ordering::Relaxed) < ECHO_HOLD;
        let mut dropped = 0u64;
        let mut peak = 0f32;
        let open = if shared.mic_shut.load(Ordering::Relaxed) {
            0.0
        } else {
            1.0
        };
        for value in chain.process(&buffer) {
            opening += (open - opening).clamp(-MIC_FADE_STEP, MIC_FADE_STEP);
            let value = value * opening;
            peak = peak.max(value.abs());
            if real.push(value).is_err() {
                dropped += 1;
            }
            // Speech recognition gets its own copy. If nobody is reading
            // (or it has fallen far behind) samples are skipped.
            let _ = tap.push(if echoing { 0.0 } else { value });
            if recording {
                let _ = record.push(value);
            }
        }
        raise_peak(&shared.processed_peak, peak);
        if dropped > 0 {
            shared.dropped_samples.fetch_add(dropped, Ordering::Relaxed);
        }
    }
}

/// The queue ends used by the realtime callbacks.
struct LoopRings {
    raw: rtrb::Producer<f32>,
    real: rtrb::Consumer<f32>,
    voice: rtrb::Consumer<f32>,
    preview: rtrb::Consumer<f32>,
    sounds: rtrb::Consumer<sounds::Pair>,
}

fn run_loop(
    config: AudioConfig,
    shared: Arc<Shared>,
    command_rx: pw::channel::Receiver<Command>,
    ready_tx: mpsc::Sender<Result<()>>,
    rings: LoopRings,
) {
    if let Err(err) = run_loop_inner(config, shared, command_rx, &ready_tx, rings) {
        // If setup already succeeded nobody is listening any more; log it.
        if ready_tx.send(Err(anyhow!("{err:#}"))).is_err() {
            log::error!("audio engine stopped: {err:#}");
        }
    }
}

fn run_loop_inner(
    config: AudioConfig,
    shared: Arc<Shared>,
    command_rx: pw::channel::Receiver<Command>,
    ready_tx: &mpsc::Sender<Result<()>>,
    rings: LoopRings,
) -> Result<()> {
    let LoopRings {
        mut raw,
        real: mut consumer,
        mut voice,
        mut preview,
        sounds: mut sound_queue,
    } = rings;
    let (mut monitor_tx, mut monitor_rx) = rtrb::RingBuffer::<f32>::new(MONITOR_CAPACITY);
    pw::init();

    let mainloop =
        pw::main_loop::MainLoopRc::new(None).context("could not create the PipeWire loop")?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .context("could not create the PipeWire context")?;
    let core = context
        .connect_rc(None)
        .context("could not connect to PipeWire (is it running?)")?;

    // ── Microphone capture ────────────────────────────────────────────────
    let capture_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => "transmogrify_capture",
        *pw::keys::NODE_DESCRIPTION => "Transmogrify (microphone input)",
        // Which device this listens to, and how loudly, is for this app to
        // say. Session managers remember both, for all apps of one role.
        "state.restore-target" => "false",
        "state.restore-props" => "false",
        // Same link group as the virtual microphone: the session manager
        // never links two nodes of one group, so we cannot end up recording
        // our own output if it becomes the default input device.
        *pw::keys::NODE_LINK_GROUP => LINK_GROUP,
    };

    let capture = StreamRc::new(core.clone(), "transmogrify-capture", capture_props)
        .context("could not create the capture stream")?;

    let _capture_listener = capture
        .add_local_listener_with_user_data(shared.clone())
        .state_changed(|_, shared, _old, new| {
            if let StreamState::Error(msg) = &new {
                log::error!("capture stream error: {msg}");
            }
            shared
                .input_state
                .store(LinkState::from_stream(&new) as u8, Ordering::Relaxed);
        })
        .process(move |stream, shared| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let offset = data.chunk().offset() as usize;
            let size = data.chunk().size() as usize;
            let Some(bytes) = data.data() else {
                return;
            };
            let end = (offset + size).min(bytes.len());
            let Some(bytes) = bytes.get(offset..end) else {
                return;
            };

            let count = (bytes.len() / F32_SIZE) as u32;
            shared.captured.fetch_add(count, Ordering::Relaxed);
            let mut peak = 0f32;
            let mut dropped = 0u64;
            for sample in bytes.as_chunks::<F32_SIZE>().0 {
                let value = f32::from_le_bytes(*sample);
                peak = peak.max(value.abs());
                if raw.push(value).is_err() {
                    dropped += 1;
                }
            }
            if peak > 0.0 {
                shared.heard.store(true, Ordering::Relaxed);
            }
            raise_peak(&shared.input_peak, peak);
            if dropped > 0 {
                shared.dropped_samples.fetch_add(dropped, Ordering::Relaxed);
            }
        })
        .register()
        .context("could not register the capture listener")?;

    // ── Virtual microphone ────────────────────────────────────────────────
    // An output stream with media.class "Audio/Source" shows up as a
    // microphone that other applications can pick as their input device.
    let source_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::MEDIA_CLASS => "Audio/Source",
        *pw::keys::NODE_NAME => config.mic_node_name.as_str(),
        *pw::keys::NODE_DESCRIPTION => config.mic_description.as_str(),
        *pw::keys::NODE_NICK => config.mic_description.as_str(),
        // Keep running even when no application is recording, so speech
        // can still be monitored and never goes stale in the queue.
        *pw::keys::NODE_ALWAYS_PROCESS => "true",
        *pw::keys::NODE_LINK_GROUP => LINK_GROUP,
    };

    let source = StreamBox::new(&core, "transmogrify-mic", source_props)
        .context("could not create the virtual microphone")?;

    let _source_listener = source
        .add_local_listener_with_user_data(shared.clone())
        .state_changed(|_, shared, _old, new| {
            if let StreamState::Error(msg) = &new {
                log::error!("virtual microphone error: {msg}");
            }
            shared
                .output_state
                .store(LinkState::from_stream(&new) as u8, Ordering::Relaxed);
        })
        .process(move |stream, shared| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };

            let muted = shared.muted.load(Ordering::Relaxed);
            let use_voice = shared.source.load(Ordering::Relaxed) == OutputSource::Voice as u8;
            let monitoring = shared.monitoring.load(Ordering::Relaxed);
            let hear_sounds = shared.hear_sounds.load(Ordering::Relaxed);
            if shared.flush_voice.swap(false, Ordering::Relaxed) {
                let stale = voice.slots();
                if let Ok(chunk) = voice.read_chunk(stale) {
                    chunk.commit_all();
                }
            }
            let mut peak = 0f32;
            let mut voice_peak = 0f32;
            let mut since_voice = shared.since_voice.load(Ordering::Relaxed);
            let frames = if let Some(bytes) = data.data() {
                let mut frames = bytes.len() / F32_SIZE;
                if requested > 0 {
                    frames = frames.min(requested);
                }
                for out in bytes.as_chunks_mut::<F32_SIZE>().0.iter_mut().take(frames) {
                    // Always drain both queues, even while muted, so nothing
                    // stale plays later.
                    let real = consumer.pop().unwrap_or(0.0);
                    let synthetic = voice.pop().unwrap_or(0.0);
                    let (sound, music) = sound_queue.pop().unwrap_or((0.0, 0.0));
                    // In passthrough the real voice is live; typed speech
                    // is mixed in on top of it.
                    let speech = if use_voice {
                        synthetic
                    } else {
                        (real + synthetic).clamp(-1.0, 1.0)
                    };
                    if monitoring || hear_sounds {
                        // Also while muted, to try things in private.
                        let heard = if monitoring {
                            sounds::add(speech, sound + music)
                        } else {
                            sounds::add(0.0, sound)
                        };
                        let _ = monitor_tx.push(heard);
                    }
                    since_voice = if synthetic.abs() > 0.001 {
                        0
                    } else {
                        since_voice.saturating_add(1)
                    };
                    let value = if muted {
                        0.0
                    } else {
                        voice_peak = voice_peak.max(speech.abs());
                        sounds::add(speech, sound + music)
                    };
                    peak = peak.max(value.abs());
                    out.copy_from_slice(&value.to_le_bytes());
                }
                frames
            } else {
                0
            };

            // Keep the delay bounded: drop the oldest samples if too many
            // are still waiting.
            let waiting = consumer.slots();
            if waiting > MAX_QUEUED {
                let excess = waiting - MAX_QUEUED / 2;
                if let Ok(chunk) = consumer.read_chunk(excess) {
                    chunk.commit_all();
                    shared
                        .dropped_samples
                        .fetch_add(excess as u64, Ordering::Relaxed);
                }
            }

            raise_peak(&shared.output_peak, peak);
            raise_peak(&shared.voice_peak, voice_peak);
            shared.since_voice.store(since_voice, Ordering::Relaxed);

            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = F32_SIZE as i32;
            *chunk.size_mut() = (frames * F32_SIZE) as u32;
        })
        .register()
        .context("could not register the virtual microphone listener")?;

    // ── Monitor ───────────────────────────────────────────────────────────
    // Plays synthesized speech and previews on the user's own speakers.
    let monitor_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => "transmogrify_monitor",
        *pw::keys::NODE_DESCRIPTION => "Transmogrify (monitor)",
        *pw::keys::NODE_LINK_GROUP => LINK_GROUP,
    };
    let monitor = StreamBox::new(&core, "transmogrify-monitor", monitor_props)
        .context("could not create the monitor stream")?;
    let _monitor_listener = monitor
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            // Hearing yourself late is confusing, so do not let a queue grow.
            let waiting = monitor_rx.slots();
            if waiting > MAX_QUEUED + 2 * requested {
                let keep = MAX_QUEUED / 2 + requested;
                if let Ok(chunk) = monitor_rx.read_chunk(waiting - keep) {
                    chunk.commit_all();
                }
            }
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let frames = if let Some(bytes) = data.data() {
                let mut frames = bytes.len() / F32_SIZE;
                if requested > 0 {
                    frames = frames.min(requested);
                }
                for out in bytes.as_chunks_mut::<F32_SIZE>().0.iter_mut().take(frames) {
                    let value = monitor_rx.pop().unwrap_or(0.0) + preview.pop().unwrap_or(0.0);
                    out.copy_from_slice(&value.clamp(-1.0, 1.0).to_le_bytes());
                }
                frames
            } else {
                0
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = F32_SIZE as i32;
            *chunk.size_mut() = (frames * F32_SIZE) as u32;
        })
        .register()
        .context("could not register the monitor listener")?;

    // All streams use mono 32-bit float at our pipeline rate.
    let format = mono_f32_format()?;
    let mut source_params =
        [Pod::from_bytes(&format).ok_or_else(|| anyhow!("invalid audio format"))?];
    source
        .connect(
            spa::utils::Direction::Output,
            None,
            StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut source_params,
        )
        .context("could not connect the virtual microphone")?;

    let mut monitor_params =
        [Pod::from_bytes(&format).ok_or_else(|| anyhow!("invalid audio format"))?];
    monitor
        .connect(
            spa::utils::Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut monitor_params,
        )
        .context("could not connect the monitor stream")?;

    // ── Choosing the microphone ───────────────────────────────────────────
    let devices = Rc::new(RefCell::new(Devices::default()));
    let registry = core.get_registry_rc().context("no PipeWire registry")?;
    // The system's defaults, and what listens to them.
    let defaults: Rc<RefCell<Option<(Metadata, MetadataListener)>>> = Rc::default();
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (devices, defaults) = (devices.clone(), defaults.clone());
            let registry = registry.downgrade();
            move |global| {
                if let Some(source) = input_source(global) {
                    devices.borrow_mut().sources.push(source);
                }
                let name = global.props.and_then(|props| props.get("metadata.name"));
                if global.type_ == ObjectType::Metadata && name == Some("default") {
                    let Some(registry) = registry.upgrade() else {
                        return;
                    };
                    let Ok(metadata) = registry.bind::<Metadata, _>(global) else {
                        return;
                    };
                    let devices = devices.clone();
                    let listener = metadata
                        .add_listener_local()
                        .property(move |_, key, _, value| {
                            // (no key: everything was cleared)
                            if key.is_none() || key == Some("default.audio.source") {
                                devices.borrow_mut().set_default(value);
                            }
                            0
                        })
                        .register();
                    defaults.replace(Some((metadata, listener)));
                }
            }
        })
        .global_remove({
            let devices = devices.clone();
            move |id| {
                devices
                    .borrow_mut()
                    .sources
                    .retain(|source| source.id != id)
            }
        })
        .register();

    let supervise = {
        let (capture, shared) = (capture.clone(), shared.clone());
        let mut watch = Watch::default();
        let mut wake = Wake::default();
        // Seconds to stay disconnected.
        let mut pause = 0.0;
        let mut connected: Option<Option<String>> = None;
        let mut last: Option<String> = None;
        let mut captured = 0;
        let mut ticks = 0;
        move || {
            ticks += 1;
            let (target, name) = match &config.input_target {
                Some(target) => (Some(target.clone()), None),
                None => {
                    let devices = devices.borrow();
                    let source = devices.choose(&config.input);
                    (
                        source.map(|source| source.name.clone()),
                        source.map(|source| source.description.clone()),
                    )
                }
            };
            let now = shared.captured.load(Ordering::Relaxed);
            let flowing = now != std::mem::replace(&mut captured, now);
            if pause > 0.0 {
                pause -= SUPERVISE_SECS;
            }
            let reconnect = match &connected {
                // At first the list of devices is still arriving.
                None => pause <= 0.0 && ticks >= 2 && (target.is_some() || ticks > 8),
                Some(current) => {
                    let failed = matches!(
                        capture.state(),
                        StreamState::Error(_) | StreamState::Unconnected
                    );
                    let dead = watch.dead(SUPERVISE_SECS, flowing, failed);
                    if dead {
                        log::warn!("the microphone stopped, connecting it again");
                    }
                    let heard = shared.heard.load(Ordering::Relaxed);
                    if let Some(seconds) = wake.nudge(SUPERVISE_SECS, heard || !flowing) {
                        log::warn!("the microphone sends only silence, opening it again");
                        let _ = capture.disconnect();
                        pause = seconds;
                        connected = None;
                        return;
                    }
                    // If it is gone, the next one is better than nothing.
                    dead || (target.is_some() && *current != target)
                }
            };
            if !reconnect {
                return;
            }
            if connected.is_some() {
                let _ = capture.disconnect();
            }
            log::info!(
                "microphone: {}",
                name.as_deref().unwrap_or("system default")
            );
            if let Err(err) = connect_capture(&capture, target.as_deref()) {
                log::error!("could not connect the microphone: {err:#}");
            }
            if let Ok(mut shown) = shared.input_name.lock() {
                *shown = name;
            }
            if target != last {
                // Another device gets its own chances.
                wake = Wake::default();
                last.clone_from(&target);
            }
            shared.heard.store(false, Ordering::Relaxed);
            connected = Some(target);
        }
    };
    let supervise = RefCell::new(supervise);
    let timer = mainloop
        .loop_()
        .add_timer(move |_| (supervise.borrow_mut())());
    let interval = std::time::Duration::from_secs_f32(SUPERVISE_SECS);
    timer
        .update_timer(Some(interval), Some(interval))
        .into_result()
        .context("could not watch the microphone")?;

    // Commands from the app arrive on the loop thread.
    let _commands = command_rx.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |command| match command {
            Command::Quit => mainloop.quit(),
        }
    });

    let _ = ready_tx.send(Ok(()));
    mainloop.run();
    Ok(())
}

/// Seconds between two looks at the microphone.
const SUPERVISE_SECS: f32 = 0.25;

/// Connects the capture stream to the device called `target`.
fn connect_capture(capture: &pw::stream::Stream, target: Option<&str>) -> Result<()> {
    let key = c"target.object";
    let value = target.map(std::ffi::CString::new).transpose()?;
    let item = spa::sys::spa_dict_item {
        key: key.as_ptr(),
        // (null removes it)
        value: value
            .as_ref()
            .map_or(std::ptr::null(), |value| value.as_ptr()),
    };
    let dict = spa::sys::spa_dict {
        flags: 0,
        n_items: 1,
        items: &item,
    };
    // SAFETY: the stream is valid, and copies what the dictionary refers to.
    unsafe { pw::sys::pw_stream_update_properties(capture.as_raw_ptr(), &dict) };
    let format = mono_f32_format()?;
    let mut params = [Pod::from_bytes(&format).ok_or_else(|| anyhow!("invalid audio format"))?];
    capture
        .connect(
            spa::utils::Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut params,
        )
        .context("could not connect the capture stream")
}

/// The device `global` stands for, if it is a microphone and not our own.
fn input_source(global: &GlobalObject<&spa::utils::dict::DictRef>) -> Option<Source> {
    let props = global.props?;
    let class = props.get("media.class")?;
    if class != "Audio/Source" && class != "Audio/Source/Virtual" {
        return None;
    }
    let name = props.get("node.name")?;
    if props.get("node.link-group") == Some(LINK_GROUP) || name == "transmogrify_mic" {
        return None;
    }
    let description = props
        .get("node.description")
        .or_else(|| props.get("node.nick"))
        .unwrap_or(name);
    Some(Source {
        id: global.id,
        name: name.to_string(),
        description: description.to_string(),
        priority: props
            .get("priority.session")
            .and_then(|priority| priority.parse().ok())
            .unwrap_or(0),
    })
}

/// Serialized format parameter: raw audio, F32LE, mono, `SAMPLE_RATE`.
fn mono_f32_format() -> Result<Vec<u8>> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);

    let object = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .map_err(|err| anyhow!("could not build the audio format: {err:?}"))?
    .0
    .into_inner();
    Ok(bytes)
}

/// A microphone (or other audio source) the user can pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    /// PipeWire node name; this is what [`AudioConfig::input_target`] takes.
    pub name: String,
    /// Name to show to the user.
    pub description: String,
}

/// Lists the audio sources PipeWire knows about, without our own virtual
/// microphone. Returns an empty list if PipeWire cannot be reached.
pub fn list_inputs() -> Vec<InputDevice> {
    match list_inputs_inner() {
        Ok(devices) => devices,
        Err(err) => {
            log::warn!("could not list microphones: {err:#}");
            Vec::new()
        }
    }
}

fn list_inputs_inner() -> Result<Vec<InputDevice>> {
    use std::cell::RefCell;
    use std::rc::Rc;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry()?;

    let devices = Rc::new(RefCell::new(Vec::new()));
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let devices = devices.clone();
            move |global| {
                if let Some(source) = input_source(global) {
                    devices.borrow_mut().push(InputDevice {
                        name: source.name,
                        description: source.description,
                    });
                }
            }
        })
        .register();

    // The server answers the sync after it has announced every object.
    let pending = core.sync(0)?;
    let _core_listener = core
        .add_listener_local()
        .done({
            let mainloop = mainloop.clone();
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    mainloop.quit();
                }
            }
        })
        .register();
    mainloop.run();

    let mut devices = devices.take();
    devices.sort_by_key(|device: &InputDevice| device.description.to_lowercase());
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_holds_the_loudest_value_until_taken() {
        let slot = AtomicU32::new(0f32.to_bits());
        raise_peak(&slot, 0.25);
        raise_peak(&slot, 0.75);
        raise_peak(&slot, 0.5);
        assert_eq!(take_peak(&slot), 0.75);
        assert_eq!(take_peak(&slot), 0.0);
    }

    #[test]
    fn link_state_round_trips_through_u8() {
        for state in [
            LinkState::Disconnected,
            LinkState::Connecting,
            LinkState::Idle,
            LinkState::Streaming,
            LinkState::Error,
        ] {
            assert_eq!(LinkState::from_u8(state as u8), state);
        }
    }

    #[test]
    fn format_parameter_is_a_valid_pod() {
        let bytes = mono_f32_format().unwrap();
        assert!(Pod::from_bytes(&bytes).is_some());
    }
}
