//! Changes speech into an RVC voice, piece by piece.
//!
//! Three networks work together on the last few seconds: HuBERT hears what
//! is said, RMVPE how high it is, and the voice turns both into sound. Only
//! the sound that is new is made, plus a little to blend it with. All of it
//! is counted in frames of 10 ms.

use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context as _, Result};
use ort::ep::ArbitrarilyConfigurableExecutionProvider as _;
use ort::session::{Session, SessionInputValue};
use ort::value::Tensor;
use realfft::RealFftPlanner;

use super::graph::{self, Shape};
use super::index::Index;
use super::torch::{Checkpoint, Value};
use super::{VoiceFile, HUBERT, RMVPE};

/// Samples in a frame at 16 kHz, which the networks listen at.
pub const FRAME: usize = 160;
/// Frames HuBERT listens to: what was said before gives words a meaning.
const READ: usize = 250;
/// Frames RMVPE listens to; it works in steps of 32.
const HEARD: usize = 64;
/// Frames the sound needs to settle; made, but not used.
const LEAD: usize = 10;
/// Frames around one that its shape depends on.
const FLOW: usize = 24;
/// Frames to blend pieces over, and to look for the best place in.
const FADE: usize = 4;
const SEARCH: usize = 1;
/// Delay the blending adds, in milliseconds.
pub const BLEND_MS: u32 = (FADE + SEARCH) as u32 * 10;
/// Nothing is made while the microphone has been quieter than this (-56 dB)
/// for half a second.
const SILENCE: f32 = 0.0016;
const SILENT_FRAMES: usize = 50;
/// The usual pitch follows this many voiced frames (5 s).
const USUAL_FRAMES: f32 = 500.0;
/// The range of pitch that voices are made for, in Hz.
const PITCH_RANGE: (f32, f32) = (50.0, 1100.0);

/// Random numbers with a normal distribution.
struct Noise(u64);

impl Noise {
    fn uniform(&mut self) -> f32 {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }

    fn fill(&mut self, out: &mut [f32]) {
        for pair in out.chunks_mut(2) {
            let length = (-2.0 * (1.0 - self.uniform()).ln()).sqrt();
            let (sin, cos) = (std::f32::consts::TAU * self.uniform()).sin_cos();
            pair[0] = length * cos;
            if let Some(second) = pair.get_mut(1) {
                *second = length * sin;
            }
        }
    }
}

/// The past, without what is older than needed.
fn shift<T: Copy>(values: &mut [T], by: usize) {
    values.copy_within(by.., 0);
}

/// How loud every pitch is, as RMVPE wants it.
struct Mel {
    fft: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    window: Vec<f32>,
    /// For each of 128 bands: the first bin, and weights from there.
    bands: Vec<(usize, Vec<f32>)>,
}

impl Mel {
    const SIZE: usize = 1024;
    const BANDS: usize = 128;

    fn new() -> Self {
        let window = (0..Self::SIZE)
            .map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / Self::SIZE as f32).cos())
            .collect();
        // Triangles from 30 to 8000 Hz, evenly spaced to the ear.
        let mel = |hz: f64| 2595.0 * (1.0 + hz / 700.0).log10();
        let (low, high) = (mel(30.0), mel(8000.0));
        let edge = |n: usize| {
            let mel = low + (high - low) * n as f64 / (Self::BANDS + 1) as f64;
            700.0 * (10f64.powf(mel / 2595.0) - 1.0)
        };
        let bands = (0..Self::BANDS)
            .map(|n| {
                let (left, middle, right) = (edge(n), edge(n + 1), edge(n + 2));
                let weights: Vec<(usize, f32)> = (0..=Self::SIZE / 2)
                    .filter_map(|bin| {
                        let hz = bin as f64 * 16_000.0 / Self::SIZE as f64;
                        let up = (hz - left) / (middle - left);
                        let down = (right - hz) / (right - middle);
                        let weight = up.min(down) * 2.0 / (right - left);
                        (weight > 0.0).then_some((bin, weight as f32))
                    })
                    .collect();
                let first = weights.first().map_or(0, |(bin, _)| *bin);
                (first, weights.into_iter().map(|(_, w)| w).collect())
            })
            .collect();
        Self {
            fft: RealFftPlanner::new().plan_fft_forward(Self::SIZE),
            window,
            bands,
        }
    }

    /// Bands by frames. `audio` has `FRAME` samples between frames.
    fn of(&self, audio: &[f32]) -> Vec<f32> {
        let frames = audio.len() / FRAME + 1;
        let mut out = vec![0.0; Self::BANDS * frames];
        let mut piece = vec![0.0; Self::SIZE];
        let mut spectrum = self.fft.make_output_vec();
        let last = audio.len() as isize - 1;
        for frame in 0..frames {
            let start = (frame * FRAME) as isize - Self::SIZE as isize / 2;
            for (n, (value, window)) in piece.iter_mut().zip(&self.window).enumerate() {
                // Mirrored at both ends.
                let mut at = (start + n as isize).abs();
                if at > last {
                    at = 2 * last - at;
                }
                *value = audio[at.max(0) as usize] * window;
            }
            if self.fft.process(&mut piece, &mut spectrum).is_err() {
                continue;
            }
            for (band, (first, weights)) in self.bands.iter().enumerate() {
                let sum: f32 = spectrum[*first..]
                    .iter()
                    .zip(weights)
                    .map(|(bin, weight)| bin.norm() * weight)
                    .sum();
                out[band * frames + frame] = sum.max(1e-5).ln();
            }
        }
        out
    }
}

/// Turns RMVPE's answer (360 steps of 20 cents) into Hz; 0 without a pitch.
fn pitch_of(frame: &[f32]) -> f32 {
    let best = frame
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or(0, |(at, _)| at);
    if frame[best] <= 0.03 {
        return 0.0;
    }
    let around = best.saturating_sub(4)..(best + 5).min(frame.len());
    let total: f32 = frame[around.clone()].iter().sum();
    let cents: f32 = around
        .map(|at| frame[at] * (20.0 * at as f32 + 1_997.379_4))
        .sum::<f32>()
        / total;
    10.0 * (cents / 1200.0).exp2()
}

/// The pitch on the scale the voice learned, from 1 to 255.
fn coarse(hz: f32) -> i64 {
    let mel = |hz: f32| 1127.0 * (1.0 + hz / 700.0).ln();
    let (low, high) = (mel(PITCH_RANGE.0), mel(PITCH_RANGE.1));
    ((mel(hz) - low) * 254.0 / (high - low) + 1.0)
        .round_ties_even()
        .clamp(1.0, 255.0) as i64
}

pub(crate) fn ort(err: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{err}")
}

/// Where the networks run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Graphics,
    /// For tests.
    Processor,
}

/// ONNX Runtime.
pub struct Runtime {
    environment: ort::environment::Environment,
    device: Device,
}

impl Runtime {
    pub fn load(library: &Path, device: Device) -> Result<Self> {
        let environment = ort::init_from(library)
            .map_err(ort)
            .with_context(|| format!("cannot use {}", library.display()))?
            .with_name("transmogrify")
            .with_telemetry(false)
            .build()
            .map_err(ort)?;
        Ok(Self {
            environment,
            device,
        })
    }

    /// A session for a model file, with no sizes known beforehand.
    pub(crate) fn open(&self, path: &Path) -> Result<Session> {
        let model =
            std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        self.session(&model, &[])
            .with_context(|| format!("cannot use {}", path.display()))
    }

    fn session(&self, model: &[u8], sizes: &[(&str, usize)]) -> Result<Session> {
        let mut builder = Session::builder(&self.environment)
            .map_err(ort)?
            .with_intra_threads(4)
            .map_err(ort)?
            // Waiting threads would take time from the game.
            .with_intra_op_spinning(false)
            .map_err(ort)?
            .with_log_level(ort::logging::LogLevel::Error)
            .map_err(ort)?;
        // Known sizes let everything that follows from them be prepared.
        for (name, size) in sizes {
            builder = builder
                .with_dimension_override(name, *size as i64)
                .map_err(ort)?;
        }
        if self.device == Device::Graphics {
            let card = ort::ep::WebGPU::default()
                // Where there are two, the fast one.
                .with_arbitrary_config("powerPreference", "high-performance")
                .build()
                .error_on_failure();
            builder = builder
                .with_execution_providers([card])
                .map_err(ort)
                .context("the graphics card cannot be used")?;
        }
        builder.commit_from_memory(model).map_err(ort)
    }
}

fn input<T>(
    name: &'static str,
    shape: [usize; 3],
    values: Vec<T>,
) -> Result<(&'static str, SessionInputValue<'static>)>
where
    T: ort::value::PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static,
{
    // A size of 0 stands for one dimension less.
    let shape: Vec<i64> = shape
        .iter()
        .filter(|n| **n > 0)
        .map(|n| *n as i64)
        .collect();
    let tensor = Tensor::from_array((shape, values)).map_err(ort)?;
    Ok((name, tensor.into()))
}

fn run(
    session: &mut Session,
    inputs: Vec<(&'static str, SessionInputValue<'static>)>,
) -> Result<Vec<f32>> {
    let outputs = session.run(inputs).map_err(ort)?;
    let (_, values) = outputs[0].try_extract_tensor::<f32>().map_err(ort)?;
    Ok(values.to_vec())
}

/// The networks that all voices share.
pub struct Listener {
    /// HuBERT for each version of RVC that has been used, so that switching
    /// between versions does not load it again.
    hubert: Vec<(u32, Session)>,
    rmvpe: Session,
    mel: Mel,
}

impl Listener {
    pub fn load(runtime: &Runtime, models: &Path) -> Result<Self> {
        let mut file = Checkpoint::open(&models.join(RMVPE))?;
        let root = file.root().clone();
        let model = graph::fill(graph::RMVPE, &mut file, &root)?;
        Ok(Self {
            hubert: Vec::new(),
            rmvpe: runtime.session(&model, &[("read", HEARD)])?,
            mel: Mel::new(),
        })
    }

    fn prepare(&mut self, runtime: &Runtime, models: &Path, version: u32) -> Result<()> {
        if self.hubert.iter().any(|(v, _)| *v == version) {
            return Ok(());
        }
        let mut file = Checkpoint::open(&models.join(HUBERT))?;
        let root = file.root().clone();
        let model = graph::fill(graph::hubert(version), &mut file, &root)?;
        let sizes = [("samples", READ * FRAME), ("read", READ / 2 - 1)];
        self.hubert
            .push((version, runtime.session(&model, &sizes)?));
        Ok(())
    }

    /// The pitch of every frame that begins in `audio`, and one more.
    fn pitch(&mut self, audio: &[f32]) -> Result<Vec<f32>> {
        let mel = self.mel.of(audio);
        let hidden = run(&mut self.rmvpe, vec![input("mel", [1, 128, HEARD], mel)?])?;
        Ok(hidden
            .as_chunks::<360>()
            .0
            .iter()
            .map(|frame| pitch_of(frame))
            .collect())
    }

    /// What is said, for every second frame, as a version of RVC hears it.
    fn words(&mut self, version: u32, audio: &[f32]) -> Result<Vec<f32>> {
        let (_, hubert) = self
            .hubert
            .iter_mut()
            .find(|(v, _)| *v == version)
            .context("no voice is loaded")?;
        run(
            hubert,
            vec![input("audio", [1, audio.len(), 0], audio.to_vec())?],
        )
    }
}

/// A voice file, read and turned into a network, before it is made ready
/// for pieces of a size.
pub struct VoiceModel {
    shape: &'static Shape,
    pitched: bool,
    model: Vec<u8>,
    index: Option<Arc<Index>>,
}

impl VoiceModel {
    pub fn read(path: &Path, index: Option<&Path>) -> Result<Self> {
        let mut file = VoiceFile::open(path)?;
        let shape = file.shape;
        let model = file.fill()?;
        let pitched = file.pitched;
        drop(file);
        let index = index.map(Index::open).transpose()?;
        if index.as_ref().is_some_and(|i| i.size() != shape.features()) {
            bail!("the index belongs to another kind of voice");
        }
        Ok(Self {
            shape,
            pitched,
            model,
            index: index.map(Arc::new),
        })
    }

    /// Which kind of voice it is: voices of one kind take as long to change
    /// a piece.
    pub fn kind(&self) -> (u32, u32, usize, bool) {
        (
            self.shape.version,
            self.shape.rate,
            self.shape.hop(),
            self.pitched,
        )
    }
}

/// A voice, ready for pieces of one size.
pub struct Voice {
    session: Session,
    shape: &'static Shape,
    pitched: bool,
    index: Option<Arc<Index>>,
    block: usize,
}

impl Voice {
    /// `block` is the number of frames in a piece.
    pub fn load(
        runtime: &Runtime,
        listener: &mut Listener,
        models: &Path,
        path: &Path,
        index: Option<&Path>,
        block: usize,
    ) -> Result<Self> {
        Self::build(
            runtime,
            listener,
            models,
            &VoiceModel::read(path, index)?,
            block,
        )
    }

    /// A voice read before, ready for pieces of `block` frames.
    pub fn build(
        runtime: &Runtime,
        listener: &mut Listener,
        models: &Path,
        read: &VoiceModel,
        block: usize,
    ) -> Result<Self> {
        let shape = read.shape;
        listener.prepare(runtime, models, shape.version)?;
        let made = LEAD + FADE + SEARCH + block;
        let sizes = [
            ("read", READ),
            ("shaped", made + FLOW),
            ("made", made),
            ("samples", made * shape.hop()),
        ];
        Ok(Self {
            session: runtime.session(&read.model, &sizes)?,
            shape,
            pitched: read.pitched,
            index: read.index.clone(),
            block,
        })
    }

    pub fn rate(&self) -> u32 {
        self.shape.rate
    }

    pub fn block(&self) -> usize {
        self.block
    }

    /// Frames of sound that are made for each piece.
    fn made(&self) -> usize {
        LEAD + FADE + SEARCH + self.block
    }
}

/// What can be changed while a voice is in use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Manner {
    /// Semitones higher: than the speaker, or than `target` if `automatic`.
    pub pitch: f32,
    /// How far the pitch moves, compared to the speaker's.
    pub expression: f32,
    /// Whether the speaker's usual pitch is moved to `target` (Hz), whoever
    /// speaks.
    pub automatic: bool,
    pub target: f32,
    /// How much of the index is used (0 to 1); more sounds more like the
    /// voice, less is clearer.
    pub index: f32,
    /// How much less of the index is used where there is no pitch, keeping
    /// consonants distinct (0 to 1).
    pub protect: f32,
    /// How much the loudness follows the speaker's, syllable by syllable
    /// (0 to 1).
    pub volume: f32,
}

impl Default for Manner {
    fn default() -> Self {
        Self {
            pitch: 0.0,
            expression: 1.0,
            automatic: false,
            target: DEFAULT_TARGET,
            index: DEFAULT_INDEX,
            protect: DEFAULT_PROTECT,
            volume: 0.0,
        }
    }
}

/// Where automatic pitch puts the speaker's usual pitch by default, in Hz:
/// between low and high voices.
pub const DEFAULT_TARGET: f32 = 160.0;
pub const TARGET_RANGE: (f32, f32) = (60.0, 600.0);
pub const DEFAULT_INDEX: f32 = 0.7;
pub const DEFAULT_PROTECT: f32 = 0.67;

/// What has been said so far, as far as it still matters.
pub struct Stream {
    audio: Vec<f32>,
    /// Pitch of each frame, 0 without one.
    pitch: Vec<f32>,
    /// Turns of the voice's tone at the start of each frame, and at the end.
    turns: Vec<f64>,
    /// Noise belongs to a moment: pieces that overlap then agree.
    shaping: Vec<f32>,
    hiss: Vec<f32>,
    noise: Noise,
    /// End of the last piece, to blend the next one with.
    held: Vec<f32>,
    /// The speaker's usual pitch (logarithm), and frames it is based on.
    usual: f32,
    known: f32,
    /// The usual loudness of speech heard and made (logarithms), and frames
    /// it is based on.
    loud_heard: f32,
    loud_made: f32,
    loud_known: f32,
    silent: bool,
}

/// Frames of `shaping` that are kept: two numbers for each of 192 channels.
const CHANNELS: usize = 192;

impl Stream {
    pub fn new(voice: &Voice) -> Self {
        let (made, hop) = (voice.made(), voice.shape.hop());
        let mut noise = Noise(1);
        let mut shaping = vec![0.0; (made + FLOW) * CHANNELS];
        let mut hiss = vec![0.0; made * hop];
        noise.fill(&mut shaping);
        noise.fill(&mut hiss);
        Self {
            audio: vec![0.0; READ * FRAME],
            pitch: vec![0.0; READ],
            turns: vec![0.0; READ + 1],
            shaping,
            hiss,
            noise,
            held: vec![0.0; FADE * hop],
            usual: 0.0,
            known: 0.0,
            loud_heard: 0.0,
            loud_made: 0.0,
            loud_known: 0.0,
            silent: true,
        }
    }

    /// Takes in a piece of speech and returns as much of the voice.
    pub fn change(
        &mut self,
        listener: &mut Listener,
        voice: &mut Voice,
        manner: Manner,
        samples: &[f32],
    ) -> Result<Vec<f32>> {
        let (block, hop) = (voice.block, voice.shape.hop());
        if samples.len() != block * FRAME {
            bail!("a piece of the wrong size");
        }
        self.take(samples, block, hop);
        let recent = &self.audio[(READ - SILENT_FRAMES.max(block)) * FRAME..];
        let level = (recent.iter().map(|s| s * s).sum::<f32>() / recent.len() as f32).sqrt();
        let (sound, fits) = if level < SILENCE {
            // Let the last piece end, and rest.
            self.silent = true;
            (vec![0.0; (FADE + SEARCH + block) * hop], false)
        } else {
            let sound = self.make(listener, voice, manner)?;
            let fits = !std::mem::take(&mut self.silent);
            let mut sound = sound[LEAD * hop..].to_vec();
            if manner.volume > 0.0 {
                self.follow(&mut sound, hop, block, manner.volume.min(1.0));
            }
            (sound, fits)
        };
        Ok(self.join(&sound, hop, block, fits))
    }

    /// Makes the loudness of `sound` (from the end of the frames heard, less
    /// the blending) rise and fall as the speaker's did, by `amount`, while
    /// each keeps its own usual loudness.
    fn follow(&mut self, sound: &mut [f32], hop: usize, block: usize, amount: f32) {
        let frames = sound.len() / hop;
        let first = READ - (FADE + SEARCH + block);
        let level = |samples: &[f32]| {
            let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
            power.sqrt().max(1e-5).ln()
        };
        // Loudness of each frame, over three frames, in and out.
        let heard: Vec<f32> = (0..frames)
            .map(|k| {
                let at = (first + k).saturating_sub(1);
                let end = (first + k + 2).min(READ);
                level(&self.audio[at * FRAME..end * FRAME])
            })
            .collect();
        let made: Vec<f32> = (0..frames)
            .map(|k| {
                let at = k.saturating_sub(1) * hop;
                let end = ((k + 2) * hop).min(sound.len());
                level(&sound[at..end])
            })
            .collect();
        // The usual loudness of speech, in and out; only the new frames
        // count, once.
        for k in frames.saturating_sub(block)..frames {
            if heard[k] > SILENCE.ln() {
                self.loud_known = (self.loud_known + 1.0).min(USUAL_FRAMES);
                self.loud_heard += (heard[k] - self.loud_heard) / self.loud_known;
                self.loud_made += (made[k] - self.loud_made) / self.loud_known;
            }
        }
        if self.loud_known < 1.0 {
            return;
        }
        let gains: Vec<f32> = heard
            .iter()
            .zip(&made)
            .map(|(heard, made)| {
                let change = (heard - self.loud_heard) - (made - self.loud_made);
                // At most 4 times louder, or quieter down to silence.
                (change * amount).min(4f32.ln()).exp()
            })
            .collect();
        // Gains change smoothly from the middle of a frame to the next.
        for (n, sample) in sound.iter_mut().enumerate() {
            let at = (n as f32 / hop as f32 - 0.5).max(0.0);
            let k = (at as usize).min(frames - 1);
            let next = (k + 1).min(frames - 1);
            let part = at - k as f32;
            *sample *= gains[k] + (gains[next] - gains[k]) * part;
        }
    }

    fn take(&mut self, samples: &[f32], block: usize, hop: usize) {
        shift(&mut self.audio, samples.len());
        let end = self.audio.len() - samples.len();
        self.audio[end..].copy_from_slice(samples);
        shift(&mut self.pitch, block);
        self.pitch[READ - block..].fill(0.0);
        shift(&mut self.turns, block);
        let last = self.turns[READ - block];
        self.turns[READ - block..].fill(last);
        shift(&mut self.shaping, block * CHANNELS);
        let end = self.shaping.len() - block * CHANNELS;
        self.noise.fill(&mut self.shaping[end..]);
        shift(&mut self.hiss, block * hop);
        let end = self.hiss.len() - block * hop;
        self.noise.fill(&mut self.hiss[end..]);
    }

    /// Hears the pitch of the last frames again, now that more is known.
    fn hear(&mut self, listener: &mut Listener, voice: &Voice, manner: Manner) -> Result<()> {
        let heard = listener.pitch(&self.audio[(READ - HEARD + 1) * FRAME..])?;
        // The first frames, and the one that has just begun, are unsure.
        let heard = &heard[3..HEARD - 1];
        for hz in heard[heard.len() - voice.block.min(heard.len())..]
            .iter()
            .filter(|hz| **hz > 0.0)
        {
            self.known = (self.known + 1.0).min(USUAL_FRAMES);
            self.usual += (hz.ln() - self.usual) / self.known;
        }
        let first = READ - heard.len();
        let (lowest, highest) = PITCH_RANGE;
        let mut higher = (manner.pitch / 12.0).exp2();
        if manner.automatic && self.known > 0.0 {
            let (low, high) = TARGET_RANGE;
            higher *= manner.target.clamp(low, high) / self.usual.exp();
        }
        for (n, hz) in heard.iter().enumerate() {
            let at = first + n;
            self.pitch[at] = if *hz > 0.0 && self.known > 0.0 {
                let moved = self.usual + (hz.ln() - self.usual) * manner.expression;
                (moved.exp() * higher).clamp(lowest, highest)
            } else {
                0.0
            };
            self.turns[at + 1] = self.turns[at] + f64::from(self.pitch[at]) / 100.0;
        }
        // Only the fraction matters; keep it exact.
        let whole = self.turns[0].floor();
        self.turns.iter_mut().for_each(|turns| *turns -= whole);
        Ok(())
    }

    /// Makes the sound of the last frames.
    fn make(
        &mut self,
        listener: &mut Listener,
        voice: &mut Voice,
        manner: Manner,
    ) -> Result<Vec<f32>> {
        let (made, hop) = (voice.made(), voice.shape.hop());
        if voice.pitched {
            self.hear(listener, voice, manner)?;
        }
        let words = listener.words(voice.shape.version, &self.audio)?;
        let width = voice.shape.features();
        let last = words.len() / width - 1;
        let mut feats = Vec::with_capacity(READ * width);
        for pair in 0..READ / 2 {
            let heard = &words[pair.min(last) * width..][..width];
            let close = voice
                .index
                .as_ref()
                // The search is slow, so only for what is about to be heard.
                .filter(|_| pair * 2 + made + 1 >= READ)
                .map(|index| index.nearest(heard));
            for frame in [pair * 2, pair * 2 + 1] {
                match &close {
                    Some(close) => {
                        let pitched = !voice.pitched || self.pitch[frame] > 0.0;
                        let index = manner.index.clamp(0.0, 1.0);
                        let protect = manner.protect.clamp(0.0, 1.0);
                        let share = index * if pitched { 1.0 } else { 1.0 - protect };
                        let mix = heard.iter().zip(close);
                        feats.extend(mix.map(|(heard, close)| heard + (close - heard) * share));
                    }
                    None => feats.extend(heard),
                }
            }
        }
        // Channels by frames.
        let shaped = made + FLOW;
        let mut shaping = Vec::with_capacity(self.shaping.len());
        for channel in 0..CHANNELS {
            shaping.extend((0..shaped).map(|frame| self.shaping[frame * CHANNELS + channel]));
        }
        let mut inputs = vec![
            input("feats", [1, READ, width], feats)?,
            input("rnd", [1, CHANNELS, shaped], shaping)?,
            input("marks", [1, made, 0], vec![0f32; made])?,
        ];
        if voice.pitched {
            let pitch = self.pitch.iter().map(|hz| coarse(*hz)).collect();
            inputs.push(input::<i64>("pitch", [1, READ, 0], pitch)?);
            inputs.push(input("source", [1, 1, made * hop], self.source(made, hop))?);
        }
        let wanted = voice.session.inputs();
        inputs.retain(|(name, _)| wanted.iter().any(|input| input.name() == *name));
        run(&mut voice.session, inputs)
    }

    /// What vocal cords would do: a tone where there is a pitch, otherwise
    /// noise.
    fn source(&self, made: usize, hop: usize) -> Vec<f32> {
        let mut source = Vec::with_capacity(made * hop);
        for frame in 0..made {
            let at = READ - made + frame;
            let hiss = &self.hiss[frame * hop..(frame + 1) * hop];
            if self.pitch[at] > 0.0 {
                let step = f64::from(self.pitch[at]) / 100.0 / hop as f64;
                source.extend(hiss.iter().enumerate().map(|(n, hiss)| {
                    let turns = (self.turns[at] + step * (n + 1) as f64).fract() as f32;
                    (turns * std::f32::consts::TAU).sin() * 0.1 + hiss * 0.003
                }));
            } else {
                source.extend(hiss.iter().map(|hiss| hiss * (0.1 / 3.0)));
            }
        }
        source
    }

    /// Blends a piece into the one before, where the two fit best.
    fn join(&mut self, sound: &[f32], hop: usize, block: usize, fits: bool) -> Vec<f32> {
        let fade = FADE * hop;
        let mut at = 0;
        if fits {
            let mut best = f32::MIN;
            for start in 0..=SEARCH * hop {
                let (mut product, mut energy) = (0.0, 1e-8);
                for (new, old) in sound[start..start + fade].iter().zip(&self.held) {
                    product += new * old;
                    energy += new * new;
                }
                let fit = product / f32::sqrt(energy);
                if fit > best {
                    (best, at) = (fit, start);
                }
            }
        }
        let sound = &sound[at..];
        let mut out = sound[..block * hop].to_vec();
        for (n, (out, held)) in out.iter_mut().zip(&self.held).enumerate() {
            let rise = (std::f32::consts::FRAC_PI_2 * n as f32 / (fade - 1) as f32).sin();
            *out = *out * rise * rise + held * (1.0 - rise * rise);
        }
        self.held.copy_from_slice(&sound[block * hop..][..fade]);
        out.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        out
    }
}

impl VoiceFile {
    fn fill(&mut self) -> Result<Vec<u8>> {
        let weights = self.weights.clone();
        graph::fill(self.shape.graph(self.pitched), &mut self.file, &weights)
    }
}

/// Reads what kind of voice a file is.
pub(super) fn describe(file: &Checkpoint) -> Result<(&'static Shape, bool, Value)> {
    let root = file.root();
    let (Some(weights), Some(config)) = (
        file.get(root, "weight"),
        file.get(root, "config")
            .and_then(|config| file.list(config)),
    ) else {
        bail!("this is not a finished RVC voice");
    };
    let version = match file.get(root, "version") {
        Some(Value::Text(version)) if version == "v2" => 2,
        _ => 1,
    };
    let pitched = !matches!(file.get(root, "f0"), Some(Value::Int(0) | Value::Other));
    let rate = match config.last() {
        Some(Value::Int(rate)) => u32::try_from(*rate).unwrap_or(0),
        Some(Value::Text(rate)) => rate.trim_end_matches('k').parse().unwrap_or(0) * 1000,
        _ => 0,
    };
    let steps: Vec<i64> = config
        .get(12)
        .and_then(|steps| file.list(steps))
        .unwrap_or_default()
        .iter()
        .map(|step| match step {
            Value::Int(step) => *step,
            _ => 0,
        })
        .collect();
    if let Some(Value::Text(kind)) = file.get(root, "vocoder") {
        if kind != "HiFi-GAN" {
            bail!("voices made with {kind} cannot be used");
        }
    }
    let shape = Shape::find(version, rate, &steps)
        .ok_or_else(|| anyhow!("this kind of RVC voice is not known ({rate} Hz, {steps:?})"))?;
    Ok((shape, pitched, weights.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_have_the_right_weights() {
        let mel = Mel::new();
        assert_eq!(mel.bands.len(), 128);
        // Compared with librosa.filters.mel(sr=16000, n_fft=1024, n_mels=128,
        // fmin=30, fmax=8000, htk=True).
        let (first, weights) = &mel.bands[100];
        assert_eq!((*first, weights.len()), (275, 12));
        assert!((weights[3] - 0.006_325_885).abs() < 1e-7);
    }

    #[test]
    fn noise_is_normal() {
        let mut values = vec![0.0; 20_001];
        Noise(3).fill(&mut values);
        let mean = values.iter().sum::<f32>() / values.len() as f32;
        let spread = values.iter().map(|v| v * v).sum::<f32>() / values.len() as f32;
        assert!(mean.abs() < 0.03 && (spread - 1.0).abs() < 0.04);
    }

    #[test]
    fn pitch_is_read_between_the_steps() {
        let cents = 1200.0 * (220f32 / 10.0).log2();
        let frame: Vec<f32> = (0..360)
            .map(|n| (-((20.0 * n as f32 + 1997.379 - cents) / 25.0).powi(2)).exp())
            .collect();
        assert!((pitch_of(&frame) - 220.0).abs() < 0.2);
        assert_eq!(pitch_of(&[0.01; 360]), 0.0);
        assert_eq!((coarse(0.0), coarse(50.0), coarse(1100.0)), (1, 1, 255));
    }

    /// Prints what the networks hear, to compare with `scripts/spike-rvc.py`:
    /// RVC_MODELS is a folder with the models, RVC_VOICE a voice, RVC_SPEECH
    /// a recording at 16 kHz.
    #[test]
    #[ignore = "needs models"]
    fn hears_the_same_as_the_script() {
        let var = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let models = var("RVC_MODELS");
        let runtime = Runtime::load(
            &super::super::library(&models),
            super::super::host::device(),
        )
        .unwrap();
        let mut listener = Listener::load(&runtime, &models).unwrap();
        let voice = var("RVC_VOICE");
        let voice = Voice::load(&runtime, &mut listener, &models, &voice, None, 8).unwrap();
        let speech = crate::wav::read(&var("RVC_SPEECH")).unwrap().samples;
        let mut stream = Stream::new(&voice);
        for piece in speech.as_chunks::<{ 8 * FRAME }>().0.iter().take(40) {
            stream.take(piece, 8, voice.shape.hop());
        }
        let pitch = listener
            .pitch(&stream.audio[(READ - HEARD + 1) * FRAME..])
            .unwrap();
        println!("pitch {pitch:?}");
        let words = listener.words(voice.shape.version, &stream.audio).unwrap();
        println!("words {} {:?}", words.len(), &words[60 * 768..60 * 768 + 4]);
    }

    /// Changes RVC_SPEECH with RVC_VOICE into RVC_OUT, without waiting.
    #[test]
    #[ignore = "needs models"]
    fn changes_a_recording() {
        let var = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let models = var("RVC_MODELS");
        let runtime = Runtime::load(
            &super::super::library(&models),
            super::super::host::device(),
        )
        .unwrap();
        let mut listener = Listener::load(&runtime, &models).unwrap();
        let (voice, index) = (var("RVC_VOICE"), std::env::var_os("RVC_INDEX"));
        let index = index.as_ref().map(Path::new);
        let mut voice = Voice::load(&runtime, &mut listener, &models, &voice, index, 8).unwrap();
        let manner = Manner {
            pitch: 12.0,
            expression: 1.0,
            ..Manner::default()
        };
        let speech = crate::wav::read(&var("RVC_SPEECH")).unwrap().samples;
        let mut stream = Stream::new(&voice);
        let mut all = Vec::new();
        for piece in speech.as_chunks::<{ 8 * FRAME }>().0.iter() {
            all.extend(
                stream
                    .change(&mut listener, &mut voice, manner, piece)
                    .unwrap(),
            );
        }
        crate::wav::write(&var("RVC_OUT"), &all, voice.rate()).unwrap();
    }

    /// Automatic pitch moves a steady 120 Hz voice to the target, and the
    /// pitch setting moves it from there: RVC_MODELS, RVC_VOICE.
    #[test]
    #[ignore = "needs models"]
    fn automatic_pitch_reaches_the_target() {
        let var = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let models = var("RVC_MODELS");
        let runtime = Runtime::load(
            &super::super::library(&models),
            super::super::host::device(),
        )
        .unwrap();
        let mut listener = Listener::load(&runtime, &models).unwrap();
        let voice =
            Voice::load(&runtime, &mut listener, &models, &var("RVC_VOICE"), None, 8).unwrap();
        for (pitch, wanted) in [(0.0, 240.0), (-12.0, 120.0)] {
            let manner = Manner {
                pitch,
                expression: 1.0,
                automatic: true,
                target: 240.0,
                ..Manner::default()
            };
            let mut stream = Stream::new(&voice);
            let mut at = 0usize;
            for _ in 0..60 {
                let piece: Vec<f32> = (0..8 * FRAME)
                    .map(|n| {
                        let t = (at + n) as f32 / 16_000.0;
                        (1..6)
                            .map(|k| {
                                (t * 120.0 * k as f32 * std::f32::consts::TAU).sin() / k as f32
                            })
                            .sum::<f32>()
                            * 0.2
                    })
                    .collect();
                at += piece.len();
                stream.take(&piece, 8, voice.shape.hop());
                stream.hear(&mut listener, &voice, manner).unwrap();
            }
            let heard: Vec<f32> = stream.pitch[READ - 20..READ - 2].to_vec();
            let mean = heard.iter().sum::<f32>() / heard.len() as f32;
            assert!((mean / wanted - 1.0).abs() < 0.03, "{pitch}: {heard:?}");
        }
    }

    /// Made sound gets louder where the speaker did, and only there.
    #[test]
    fn loudness_follows_the_speaker() {
        let (hop, block) = (480, 8);
        let mut stream = Stream {
            audio: vec![0.0; READ * FRAME],
            pitch: vec![0.0; READ],
            turns: vec![0.0; READ + 1],
            shaping: Vec::new(),
            hiss: Vec::new(),
            noise: Noise(1),
            held: vec![0.0; FADE * hop],
            usual: 0.0,
            known: 0.0,
            loud_heard: 0.0,
            loud_made: 0.0,
            loud_known: 0.0,
            silent: true,
        };
        let frames = FADE + SEARCH + block;
        let steady = |stream: &mut Stream, louder: bool| {
            for (n, sample) in stream.audio.iter_mut().enumerate() {
                let frame = n / FRAME;
                let level = if louder && frame >= READ - 4 {
                    0.2
                } else {
                    0.05
                };
                *sample = level * if n % 2 == 0 { 1.0 } else { -1.0 };
            }
            let mut sound: Vec<f32> = (0..frames * hop)
                .map(|n| 0.3 * if n % 2 == 0 { 1.0 } else { -1.0 })
                .collect();
            stream.follow(&mut sound, hop, block, 1.0);
            sound
        };
        // Learning the usual loudness first: nothing changes.
        for _ in 0..20 {
            let sound = steady(&mut stream, false);
            assert!(sound.iter().all(|s| (s.abs() - 0.3).abs() < 0.01));
        }
        let sound = steady(&mut stream, true);
        let start = sound[hop..2 * hop]
            .iter()
            .map(|s| s.abs())
            .fold(0.0, f32::max);
        let end = sound[(frames - 1) * hop..]
            .iter()
            .map(|s| s.abs())
            .fold(0.0, f32::max);
        assert!((start - 0.3).abs() < 0.02, "{start}");
        assert!(end > 0.9, "{end}");
    }

    /// Pieces of one steady tone join without a seam.
    #[test]
    fn pieces_join() {
        let (hop, block) = (480, 8);
        let tone = |at: usize| (at as f32 * 200.0 / 48_000.0 * std::f32::consts::TAU).sin() * 0.5;
        let mut stream = Stream {
            audio: vec![0.0; READ * FRAME],
            pitch: vec![0.0; READ],
            turns: vec![0.0; READ + 1],
            shaping: Vec::new(),
            hiss: Vec::new(),
            noise: Noise(1),
            held: vec![0.0; FADE * hop],
            usual: 0.0,
            known: 0.0,
            loud_heard: 0.0,
            loud_made: 0.0,
            loud_known: 0.0,
            silent: true,
        };
        let mut all = Vec::new();
        for piece in 0..10 {
            // Each starts somewhere else in the tone.
            let start = piece * 1234;
            let sound: Vec<f32> = (0..(FADE + SEARCH + block) * hop)
                .map(|n| tone(start + n))
                .collect();
            all.extend(stream.join(&sound, hop, block, piece > 0));
        }
        assert_eq!(all.len(), 10 * block * hop);
        let steepest = tone(1) * 1.1;
        assert!(all.windows(2).all(|w| (w[1] - w[0]).abs() < steepest));
        let quiet = all[FADE * hop..]
            .chunks(240)
            .map(|c| c.iter().fold(0f32, |peak, s| peak.max(s.abs())))
            .fold(f32::MAX, f32::min);
        assert!(quiet > 0.45, "{quiet}");
    }
}
