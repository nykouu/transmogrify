//! The processing chain: the filters and plugins the microphone passes
//! through, in order.
//!
//! [`ChainConfig`] is what the user set up and is saved to disk.
//! [`Chain`] runs it on the audio side. Parts that take time to start (models
//! and plugins) are loaded in the background; sound passes them unchanged
//! until they are ready, and again if they fail.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

use anyhow::{anyhow, Context as _, Result};
use serde::{Deserialize, Serialize};
use sherpa_onnx::{LinearResampler, OnlineSpeechDenoiser, OnlineSpeechDenoiserConfig};
use transmogrify_plugins::{Control, Event, PluginInfo, PluginRef, RemotePlugin};

use crate::denoise::{Cleaner, NoiseSuppression};
use crate::filters::{self, to_db, Filter, FilterKind, Params};
use crate::models::{VOICE_LOCK_CHUNK, VOICE_LOCK_ENROLL};
use crate::SAMPLE_RATE;

/// One filter or plugin in the chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageConfig {
    /// Stays the same when the stage is moved or changed.
    pub id: u32,
    pub kind: FilterKind,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Params::is_empty")]
    pub params: Params,
    /// A recording of the voice to keep (Voice Lock); without one, the first
    /// voice heard is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRef>,
    /// The plugin's own settings, as it saved them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The user chose their own combination, even if it happens to match a
    /// recipe.
    #[serde(default)]
    pub own: bool,
    /// The last recording of the user's voice, for new Voice Lock stages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<PathBuf>,
    #[serde(default, rename = "stage")]
    pub stages: Vec<StageConfig>,
    /// The user's own combination, kept while a recipe is in use.
    #[serde(default, rename = "own-stage", skip_serializing_if = "Vec::is_empty")]
    pub own_stages: Vec<StageConfig>,
}

impl Default for ChainConfig {
    fn default() -> Self {
        Recipe::Clean.build()
    }
}

/// Ready-made chains to start from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recipe {
    /// Only what speech recognition needs.
    Clean,
    Noisy,
    Company,
    Broadcast,
}

impl Recipe {
    pub const ALL: [Self; 4] = [Self::Clean, Self::Noisy, Self::Company, Self::Broadcast];

    pub fn build(self) -> ChainConfig {
        use FilterKind as K;
        let stages: &[(K, &[(&str, f32)])] = match self {
            Self::Clean => &[(K::NoiseSuppression, &[])],
            Self::Noisy => &[
                (K::Rumble, &[("frequency", 100.0)]),
                (K::NoiseSuppression, &[("level", 1.0)]),
                (K::Gate, &[("threshold", -50.0)]),
                (K::AutoVolume, &[]),
                (K::Limiter, &[]),
            ],
            Self::Company => &[(K::VoiceLock, &[]), (K::AutoVolume, &[]), (K::Limiter, &[])],
            Self::Broadcast => &[
                (K::Rumble, &[]),
                (K::NoiseSuppression, &[("level", 0.0)]),
                (K::Tone, &[("bass", 2.5), ("clarity", 2.0), ("treble", 2.0)]),
                (K::DeEsser, &[("amount", 40.0)]),
                (K::Compressor, &[("amount", 50.0)]),
                (K::Limiter, &[]),
            ],
        };
        let mut config = ChainConfig {
            enabled: true,
            own: false,
            voice: None,
            stages: Vec::new(),
            own_stages: Vec::new(),
        };
        for (kind, params) in stages {
            let stage = config.add(*kind);
            for (key, value) in *params {
                kind.set(&mut stage.params, key, *value);
            }
        }
        config
    }
}

impl ChainConfig {
    /// The recipe in use; `None` for the user's own combination.
    pub fn recipe(&self) -> Option<Recipe> {
        if self.own {
            return None;
        }
        Recipe::ALL.into_iter().find(|r| r.build().same_as(self))
    }

    /// Switches to a recipe, keeping the user's own combination for later.
    pub fn use_recipe(&mut self, recipe: Recipe) {
        let own = self.recipe().is_none();
        let old = std::mem::replace(&mut self.stages, recipe.build().stages);
        if own {
            self.own_stages = old;
        }
        self.own = false;
        for stage in &mut self.stages {
            if stage.kind == FilterKind::VoiceLock {
                stage.sample.clone_from(&self.voice);
            }
        }
    }

    /// Goes back to the user's own combination. If there is none yet, it
    /// starts as what is in use now.
    pub fn use_own(&mut self) {
        if self.recipe().is_some() && !self.own_stages.is_empty() {
            self.stages = std::mem::take(&mut self.own_stages);
        }
        self.own = true;
    }

    /// Sets whose voice Voice Lock keeps. Returns the recording used before.
    pub fn set_voice(&mut self, voice: Option<PathBuf>) -> Option<PathBuf> {
        for stage in self.stages.iter_mut().chain(&mut self.own_stages) {
            if stage.kind == FilterKind::VoiceLock {
                stage.sample.clone_from(&voice);
            }
        }
        std::mem::replace(&mut self.voice, voice)
    }

    /// Appends a filter with its default settings.
    pub fn add(&mut self, kind: FilterKind) -> &mut StageConfig {
        let id = self.stages.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let mut params = Params::new();
        if kind == FilterKind::Compressor {
            kind.set(&mut params, "amount", kind.value(&Params::new(), "amount"));
        }
        self.stages.push(StageConfig {
            id,
            kind,
            enabled: true,
            params,
            sample: self.voice.clone().filter(|_| kind == FilterKind::VoiceLock),
            plugin: None,
            state: None,
        });
        self.stages.last_mut().expect("just added")
    }

    pub fn add_plugin(&mut self, plugin: PluginRef) -> &mut StageConfig {
        let stage = self.add(FilterKind::Plugin);
        stage.plugin = Some(plugin);
        stage
    }

    pub fn stage_mut(&mut self, id: u32) -> Option<&mut StageConfig> {
        self.stages.iter_mut().find(|stage| stage.id == id)
    }

    pub fn remove(&mut self, id: u32) {
        self.stages.retain(|stage| stage.id != id);
    }

    /// Moves a stage to `to`, a position counted before it is taken out:
    /// 0 is first, the number of stages is last.
    pub fn move_to(&mut self, id: u32, to: usize) {
        if let Some(at) = self.stages.iter().position(|stage| stage.id == id) {
            let stage = self.stages.remove(at);
            let to = if to > at { to - 1 } else { to };
            self.stages.insert(to.min(self.stages.len()), stage);
        }
    }

    /// Moves a stage one place towards the start or the end.
    pub fn shift(&mut self, id: u32, later: bool) {
        if let Some(at) = self.stages.iter().position(|stage| stage.id == id) {
            let to = if later { at + 1 } else { at.wrapping_sub(1) };
            if to < self.stages.len() {
                self.stages.swap(at, to);
            }
        }
    }

    /// True if both sound the same: ids and how a value is written do not
    /// matter.
    pub fn same_as(&self, other: &Self) -> bool {
        self.stages.len() == other.stages.len()
            && self.stages.iter().zip(&other.stages).all(|(a, b)| {
                a.kind == b.kind
                    && a.enabled == b.enabled
                    && a.plugin == b.plugin
                    && a.kind.params().iter().all(|spec| {
                        a.kind.value(&a.params, spec.key) == b.kind.value(&b.params, spec.key)
                    })
            })
    }

    fn path() -> PathBuf {
        crate::settings::Settings::path().with_file_name("processing.toml")
    }

    /// Loads the chain. If there is none yet, starts with the noise
    /// suppression chosen in an earlier version, if any.
    pub fn load(earlier: Option<NoiseSuppression>) -> Self {
        let path = Self::path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match toml::from_str::<Self>(&text) {
                Ok(mut config) => {
                    // Saved before the recording had a place of its own.
                    if config.voice.is_none() {
                        config.voice = config.stages.iter().find_map(|s| s.sample.clone());
                    }
                    return config;
                }
                Err(err) => log::warn!("ignoring {}: {err}", path.display()),
            }
        }
        let mut config = Self::default();
        match earlier {
            Some(NoiseSuppression::Off) => config.stages[0].enabled = false,
            Some(NoiseSuppression::Normal) => {
                config.stages[0].params.insert("level".into(), 0.0);
            }
            Some(NoiseSuppression::Strong) | None => {}
        }
        config
    }

    pub fn save(&self) {
        let path = Self::path();
        let result = toml::to_string_pretty(self)
            .context("cannot encode the chain")
            .and_then(|text| {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let partial = path.with_extension("partial");
                std::fs::write(&partial, text)?;
                Ok(std::fs::rename(&partial, &path)?)
            });
        if let Err(err) = result {
            log::warn!("could not save {}: {err:#}", path.display());
        }
    }
}

/// How a stage is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum StageStatus {
    Loading,
    Ready,
    /// Working, but the computer cannot keep up with it right now; sound
    /// passes it unchanged meanwhile.
    Slow,
    /// Not working; sound passes it unchanged.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChainEvent {
    Status(u32, StageStatus),
    /// A plugin is loaded.
    Plugin(u32, PluginInfo),
    /// Plugin settings changed, with how the plugin writes them.
    Values(u32, Vec<(u32, f64, String)>),
    /// A plugin's settings to save in [`StageConfig::state`].
    State(u32, String),
}

/// What the user wants from a running chain.
#[derive(Debug, Clone)]
pub enum ChainCommand {
    Configure(ChainConfig),
    SetPluginParam(u32, u32, f64),
    OpenEditor(u32),
    /// Loads a stage again after it failed.
    Restart(u32),
}

/// Levels around one stage, for meters.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StageLevels {
    /// Loudest sound going in since the last look (0.0 to 1.0).
    pub input: f32,
    /// How much the stage turns the sound down, in dB.
    pub reduction: f32,
}

pub type Levels = Arc<Mutex<HashMap<u32, StageLevels>>>;

/// A stage at work. Returns as much audio as is ready, which may lag behind.
trait Processor: Send {
    fn process(&mut self, samples: Vec<f32>) -> Result<Vec<f32>>;
    /// Takes new settings; false if it has to be loaded again for them.
    fn update(&mut self, config: &StageConfig) -> bool;
    fn reduction(&self) -> f32 {
        0.0
    }
    fn control(&self) -> Option<Control> {
        None
    }
    /// Whether it cannot keep up right now.
    fn slow(&self) -> bool {
        false
    }
}

struct Simple(Box<dyn Filter>);

impl Processor for Simple {
    fn process(&mut self, mut samples: Vec<f32>) -> Result<Vec<f32>> {
        self.0.process(&mut samples);
        Ok(samples)
    }
    fn update(&mut self, config: &StageConfig) -> bool {
        self.0.set(&config.params);
        true
    }
    fn reduction(&self) -> f32 {
        self.0.reduction()
    }
}

fn noise_level(config: &StageConfig) -> NoiseSuppression {
    if FilterKind::NoiseSuppression.value(&config.params, "level") >= 0.5 {
        NoiseSuppression::Strong
    } else {
        NoiseSuppression::Normal
    }
}

impl Processor for Cleaner {
    fn process(&mut self, samples: Vec<f32>) -> Result<Vec<f32>> {
        Ok(Cleaner::process(self, &samples))
    }
    fn update(&mut self, config: &StageConfig) -> bool {
        self.set_level(
            noise_level(config),
            FilterKind::NoiseSuppression.value(&config.params, "depth"),
        );
        true
    }
}

/// Keeps one person's voice and removes everyone else's (VoxLock).
///
/// The model works at 16 kHz in chunks, and at times stops for a while (it
/// learns the voice from the first seconds of speech when given no sample).
/// So it runs on a thread of its own, and what comes out is the microphone
/// delayed by [`VoiceLock::DELAY`]: the isolated voice where it is ready in
/// time, the microphone as it is where not, with a short fade between them.
/// Nothing is ever missing, so nothing crackles.
struct VoiceLock {
    sample: Option<PathBuf>,
    to_worker: Option<mpsc::Sender<Vec<f32>>>,
    from_worker: mpsc::Receiver<Vec<f32>>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// The microphone, from `taken` on.
    original: std::collections::VecDeque<f32>,
    /// Isolated voice, from `isolated_at` on.
    isolated: std::collections::VecDeque<f32>,
    isolated_at: u64,
    /// Samples given out, the first [`VoiceLock::DELAY`] of them silence.
    given: u64,
    /// How much of the isolated voice is heard (it fades in and out).
    wet: f32,
    /// Whether it was told that the model fell behind.
    late: bool,
    /// How much of the recent sound had no isolated voice in time.
    missing: f32,
    behind: bool,
    reduction: Arc<std::sync::atomic::AtomicU32>,
}

/// Makes 48 kHz audio of 16 kHz audio, with a filter steep enough that
/// nothing above 8 kHz is made up (linear resampling leaves a hiss of
/// mirrored sound there).
struct Upsampler {
    taps: Vec<f32>,
    history: std::collections::VecDeque<f32>,
}

impl Upsampler {
    const FACTOR: usize = 3;
    /// Odd, so the delay is a whole number of samples: [`Self::DELAY`].
    const TAPS: usize = 97;
    const DELAY: usize = (Self::TAPS - 1) / 2;

    fn new() -> Self {
        let cutoff = 7300.0 / SAMPLE_RATE as f64;
        let middle = (Self::TAPS - 1) as f64 / 2.0;
        let taps = (0..Self::TAPS)
            .map(|i| {
                let t = i as f64 - middle;
                let sinc = if t == 0.0 {
                    2.0 * cutoff
                } else {
                    (std::f64::consts::TAU * cutoff * t).sin() / (std::f64::consts::PI * t)
                };
                // Blackman window.
                let x = std::f64::consts::TAU * i as f64 / (Self::TAPS - 1) as f64;
                let window = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
                (sinc * window * Self::FACTOR as f64) as f32
            })
            .collect();
        let per_phase = Self::TAPS.div_ceil(Self::FACTOR);
        Self {
            taps,
            history: std::iter::repeat_n(0.0, per_phase).collect(),
        }
    }

    fn run(&mut self, samples: &[f32]) -> Vec<f32> {
        let per_phase = self.history.len();
        let mut out = Vec::with_capacity(samples.len() * Self::FACTOR);
        for &sample in samples {
            self.history.pop_back();
            self.history.push_front(sample);
            for phase in 0..Self::FACTOR {
                let mut sum = 0.0;
                for k in 0..per_phase {
                    if let Some(tap) = self.taps.get(k * Self::FACTOR + phase) {
                        sum += tap * self.history[k];
                    }
                }
                out.push(sum);
            }
        }
        out
    }
}

/// The part of [`VoiceLock`] that runs the model.
struct Isolator {
    model: OnlineSpeechDenoiser,
    down: LinearResampler,
    up: Upsampler,
    /// 16 kHz audio waiting for a full chunk.
    waiting: Vec<f32>,
    /// The microphone and the model's voice, not yet joined.
    original: Vec<f32>,
    after: Vec<f32>,
    /// Splits both at the top of the model's range: below, the model's
    /// voice; above, the microphone's, turned down as much as the model
    /// turns down the sounds below.
    split_low: [filters::Biquad; 2],
    split_high: [filters::Biquad; 2],
    split_ref: [filters::Biquad; 2],
    gain: f32,
    /// Samples still to drop at the start, made of the zeros above.
    early: usize,
}

impl Isolator {
    const RATE: i32 = 16_000;
    /// The model needs chunks of at least 40 ms to keep up.
    const CHUNK: usize = 960;
    /// Where the model's voice ends and the microphone's begins.
    const SPLIT: f32 = 6500.0;

    fn new(model: OnlineSpeechDenoiser) -> Result<Self> {
        let resampler =
            |from, to| LinearResampler::create(from, to).ok_or_else(|| anyhow!("no resampler"));
        let full = SAMPLE_RATE as i32;
        // Two Butterworth halves make a Linkwitz-Riley split, whose two
        // sides add up to the whole again.
        let pair = |high: bool| {
            let mut pair = [filters::Biquad::default(); 2];
            for half in &mut pair {
                if high {
                    half.high_pass(Self::SPLIT, std::f32::consts::FRAC_1_SQRT_2);
                } else {
                    half.low_pass(Self::SPLIT, std::f32::consts::FRAC_1_SQRT_2);
                }
            }
            pair
        };
        Ok(Self {
            model,
            down: resampler(full, Self::RATE)?,
            up: Upsampler::new(),
            waiting: Vec::new(),
            // The microphone waits for the upsampler's delay.
            original: vec![0.0; Upsampler::DELAY],
            after: Vec::new(),
            split_low: pair(false),
            split_high: pair(true),
            split_ref: pair(false),
            gain: 1.0,
            early: Upsampler::DELAY,
        })
    }

    /// Takes microphone audio; returns as much isolated voice as is ready,
    /// in step with what was taken.
    fn run(&mut self, samples: &[f32], reduction: &std::sync::atomic::AtomicU32) -> Vec<f32> {
        self.original.extend_from_slice(samples);
        // The resamplers return garbage for empty chunks.
        let low = self.down.resample(samples, false);
        self.waiting.extend(low);
        while self.waiting.len() >= Self::CHUNK {
            let chunk: Vec<f32> = self.waiting.drain(..Self::CHUNK).collect();
            let clean = self.model.run(&chunk, Self::RATE).samples;
            if !clean.is_empty() {
                self.after.extend(self.up.run(&clean));
            }
        }

        const FRAME: usize = SAMPLE_RATE as usize / 100;
        let ready = self.after.len().min(self.original.len()) / FRAME * FRAME;
        let mut out = Vec::with_capacity(ready);
        let run = |pair: &mut [filters::Biquad; 2], x: f32| {
            let first = pair[0].run(x);
            pair[1].run(first)
        };
        for at in (0..ready).step_by(FRAME) {
            let mut low = [0f32; FRAME];
            let mut high = [0f32; FRAME];
            let (mut kept, mut was) = (0f32, 0f32);
            for i in 0..FRAME {
                low[i] = run(&mut self.split_low, self.after[at + i]);
                high[i] = run(&mut self.split_high, self.original[at + i]);
                let before = run(&mut self.split_ref, self.original[at + i]);
                kept += low[i] * low[i];
                was += before * before;
            }
            let target = (kept / (was + 1e-9)).sqrt().min(1.0);
            let step = (target - self.gain) / FRAME as f32;
            for i in 0..FRAME {
                self.gain += step;
                out.push(low[i] + high[i] * self.gain);
            }
        }
        self.after.drain(..ready);
        self.original.drain(..ready);
        reduction.store(
            (-to_db(self.gain)).to_bits(),
            std::sync::atomic::Ordering::Relaxed,
        );
        // What came before the microphone's first sample.
        let early = self.early.min(out.len());
        self.early -= early;
        out.drain(..early);
        out
    }
}

impl VoiceLock {
    /// How far behind the microphone the output runs: one chunk of the
    /// model (60 ms), the time it takes, and room for the audio arriving
    /// unevenly.
    const DELAY: u64 = SAMPLE_RATE as u64 * 150 / 1000;
    /// Samples to fade between the isolated voice and the microphone.
    const FADE: f32 = SAMPLE_RATE as f32 * 0.02;

    fn load(models_root: &Path, sample: Option<PathBuf>) -> Result<Self> {
        let model_path = |name: &str| {
            let path = models_root.join(name);
            if path.is_file() {
                Ok(Some(path.to_string_lossy().into_owned()))
            } else {
                Err(anyhow!("its model is not installed"))
            }
        };
        let mut config = OnlineSpeechDenoiserConfig::default();
        config.model.voxlock.enroll_model = model_path(VOICE_LOCK_ENROLL)?;
        config.model.voxlock.chunk_model = model_path(VOICE_LOCK_CHUNK)?;
        config.model.voxlock.voice_sample = sample
            .as_ref()
            .filter(|path| path.is_file())
            .map(|path| path.to_string_lossy().into_owned());
        // More threads where there are cores to spare: it has to keep up.
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        config.model.num_threads = (cores / 4).clamp(2, 4) as i32;
        let model = OnlineSpeechDenoiser::create(&config)
            .ok_or_else(|| anyhow!("its model could not be loaded"))?;
        let mut isolator = Isolator::new(model)?;

        let (to_worker, worker_rx) = mpsc::channel::<Vec<f32>>();
        let (worker_tx, from_worker) = mpsc::channel();
        let reduction = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let shown = reduction.clone();
        let worker = std::thread::Builder::new()
            .name("voice-lock".into())
            .spawn(move || {
                while let Ok(mut samples) = worker_rx.recv() {
                    // Take everything that is waiting at once.
                    while let Ok(more) = worker_rx.try_recv() {
                        samples.extend(more);
                    }
                    let done = isolator.run(&samples, &shown);
                    if !done.is_empty() && worker_tx.send(done).is_err() {
                        break;
                    }
                }
            })
            .context("cannot start Voice Lock")?;
        Ok(Self {
            sample,
            to_worker: Some(to_worker),
            from_worker,
            worker: Some(worker),
            original: std::collections::VecDeque::new(),
            isolated: std::collections::VecDeque::new(),
            isolated_at: 0,
            given: 0,
            wet: 0.0,
            late: false,
            missing: 0.0,
            behind: false,
            reduction,
        })
    }
}

impl Drop for VoiceLock {
    fn drop(&mut self) {
        // The worker ends when nothing more can come.
        self.to_worker.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Processor for VoiceLock {
    fn process(&mut self, samples: Vec<f32>) -> Result<Vec<f32>> {
        if samples.is_empty() {
            return Ok(samples);
        }
        let count = samples.len();
        self.original.extend(samples.iter().copied());
        if let Some(worker) = &self.to_worker {
            let _ = worker.send(samples);
        }
        while let Ok(done) = self.from_worker.try_recv() {
            self.isolated.extend(done);
        }

        let mut out = Vec::with_capacity(count);
        let mut missed = false;
        let mut missing = 0usize;
        for _ in 0..count {
            // At first there is nothing to give yet but silence.
            let Some(position) = self.given.checked_sub(Self::DELAY) else {
                out.push(0.0);
                self.given += 1;
                continue;
            };
            let dry = self.original.pop_front().unwrap_or(0.0);
            // Isolated voice that came too late is of no use.
            while self.isolated_at < position && self.isolated.pop_front().is_some() {
                self.isolated_at += 1;
            }
            let ready = if self.isolated_at == position {
                self.isolated.pop_front()
            } else {
                None
            };
            if ready.is_some() {
                self.isolated_at += 1;
            }
            missed = ready.is_none();
            missing += usize::from(missed);
            let target = if missed { 0.0 } else { 1.0 };
            self.wet += (target - self.wet).clamp(-1.0 / Self::FADE, 1.0 / Self::FADE);
            out.push(ready.unwrap_or(dry) * self.wet + dry * (1.0 - self.wet));
            self.given += 1;
        }
        // Over about the last second, once it has started.
        if self.isolated_at > 0 {
            let share = missing as f32 / count as f32;
            let weight = (count as f32 / SAMPLE_RATE as f32).min(1.0);
            self.missing += (share - self.missing) * weight;
            self.behind = if self.behind {
                self.missing > 0.2
            } else {
                self.missing > 0.5
            };
        }
        if missed && self.isolated_at > 0 && !self.late {
            self.late = true;
            log::warn!("Voice Lock fell behind; the microphone goes out as it is while it does");
        }
        Ok(out)
    }
    fn update(&mut self, config: &StageConfig) -> bool {
        config.sample == self.sample
    }
    fn reduction(&self) -> f32 {
        let reduction = f32::from_bits(self.reduction.load(std::sync::atomic::Ordering::Relaxed));
        reduction * self.wet
    }
    fn slow(&self) -> bool {
        self.behind
    }
}

impl Processor for RemotePlugin {
    fn process(&mut self, mut samples: Vec<f32>) -> Result<Vec<f32>> {
        RemotePlugin::process(self, &mut samples)?;
        Ok(samples)
    }
    fn update(&mut self, _: &StageConfig) -> bool {
        true
    }
    fn control(&self) -> Option<Control> {
        Some(RemotePlugin::control(self))
    }
}

enum Body {
    Loading,
    Ready(Box<dyn Processor>),
    Failed,
}

struct Stage {
    config: StageConfig,
    body: Body,
    /// Tells results of an earlier load from the current one.
    attempt: u64,
    /// Whether it was last reported as unable to keep up.
    slow: bool,
}

type Loaded = (u32, u64, Result<Box<dyn Processor>>);

/// Runs a [`ChainConfig`].
pub struct Chain {
    models_root: PathBuf,
    enabled: bool,
    stages: Vec<Stage>,
    attempts: u64,
    loaded_tx: mpsc::Sender<Loaded>,
    loaded: mpsc::Receiver<Loaded>,
    events: mpsc::Sender<ChainEvent>,
    levels: Levels,
}

impl Chain {
    pub fn new(models_root: &Path, events: mpsc::Sender<ChainEvent>, levels: Levels) -> Self {
        let (loaded_tx, loaded) = mpsc::channel();
        Self {
            models_root: models_root.to_path_buf(),
            enabled: true,
            stages: Vec::new(),
            attempts: 0,
            loaded_tx,
            loaded,
            events,
            levels,
        }
    }

    pub fn command(&mut self, command: ChainCommand) {
        let control = |stages: &[Stage], id: u32| {
            stages
                .iter()
                .find(|s| s.config.id == id)
                .and_then(|stage| match &stage.body {
                    Body::Ready(processor) => processor.control(),
                    _ => None,
                })
        };
        match command {
            ChainCommand::Configure(config) => self.configure(config),
            ChainCommand::SetPluginParam(stage, id, value) => {
                if let Some(control) = control(&self.stages, stage) {
                    control.set_param(id, value);
                }
            }
            ChainCommand::OpenEditor(stage) => {
                if let Some(control) = control(&self.stages, stage) {
                    control.open_editor();
                }
            }
            ChainCommand::Restart(id) => {
                if let Some(at) = self.stages.iter().position(|s| s.config.id == id) {
                    self.start(at);
                }
            }
        }
    }

    fn configure(&mut self, config: ChainConfig) {
        self.enabled = config.enabled;
        let mut old: HashMap<u32, Stage> =
            self.stages.drain(..).map(|s| (s.config.id, s)).collect();
        for config in config.stages {
            // A different filter under the same id is a different stage.
            let known = old
                .remove(&config.id)
                .filter(|s| s.config.kind == config.kind && s.config.plugin == config.plugin);
            let at = self.stages.len();
            let start = match known {
                Some(mut stage) => {
                    let keeps = match &mut stage.body {
                        Body::Ready(processor) => processor.update(&config),
                        Body::Loading | Body::Failed => stage.config.sample == config.sample,
                    };
                    stage.config = config;
                    self.stages.push(stage);
                    // What was never switched on is not loaded yet.
                    !keeps || self.stages[at].attempt == 0
                }
                None => {
                    self.stages.push(Stage {
                        config,
                        body: Body::Failed,
                        attempt: 0,
                        slow: false,
                    });
                    true
                }
            };
            if start && self.stages[at].config.enabled {
                self.start(at);
            }
        }
        if let Ok(mut levels) = self.levels.lock() {
            levels.retain(|id, _| self.stages.iter().any(|s| s.config.id == *id));
        }
        // Ending a plugin process takes a moment; do not wait for it here.
        if !old.is_empty() {
            std::thread::spawn(move || drop(old));
        }
    }

    /// (Re)creates the stage's processor.
    fn start(&mut self, at: usize) {
        self.attempts += 1;
        let attempt = self.attempts;
        let stage = &mut self.stages[at];
        stage.attempt = attempt;
        let config = stage.config.clone();
        if let Some(filter) = filters::create(config.kind, &config.params) {
            stage.body = Body::Ready(Box::new(Simple(filter)));
            let _ = self
                .events
                .send(ChainEvent::Status(config.id, StageStatus::Ready));
            return;
        }
        let before = std::mem::replace(&mut stage.body, Body::Loading);
        let _ = self
            .events
            .send(ChainEvent::Status(config.id, StageStatus::Loading));
        let (results, events) = (self.loaded_tx.clone(), self.events.clone());
        let models_root = self.models_root.clone();
        std::thread::spawn(move || {
            drop(before);
            let id = config.id;
            let result = load(config, &models_root, events);
            let _ = results.send((id, attempt, result));
        });
    }

    fn take_loaded(&mut self) {
        while let Ok((id, attempt, result)) = self.loaded.try_recv() {
            let Some(stage) = self
                .stages
                .iter_mut()
                .find(|s| s.config.id == id && s.attempt == attempt)
            else {
                continue;
            };
            let status = match result {
                Ok(mut processor) => {
                    // Settings may have changed while it was loading.
                    processor.update(&stage.config);
                    stage.body = Body::Ready(processor);
                    stage.slow = false;
                    StageStatus::Ready
                }
                Err(err) => {
                    log::warn!("{} is unavailable: {err:#}", stage.config.kind.name());
                    stage.body = Body::Failed;
                    StageStatus::Failed(format!("{err:#}"))
                }
            };
            let _ = self.events.send(ChainEvent::Status(id, status));
        }
    }

    /// Passes audio through the chain. What comes out lags behind by the
    /// delay of the stages, so lengths differ from call to call.
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        self.take_loaded();
        let mut audio = samples.to_vec();
        if !self.enabled {
            return audio;
        }
        for stage in &mut self.stages {
            if audio.is_empty() {
                break;
            }
            let input = audio.iter().fold(0f32, |peak, s| peak.max(s.abs()));
            let mut reduction = 0.0;
            if let (true, Body::Ready(processor)) = (stage.config.enabled, &mut stage.body) {
                // Kept for the case that a plugin dies on it.
                let untouched = (stage.config.kind == FilterKind::Plugin).then(|| audio.clone());
                match processor.process(audio) {
                    Ok(done) => audio = done,
                    Err(err) => {
                        log::warn!("plugin stopped: {err:#}");
                        stage.body = Body::Failed;
                        audio = untouched.unwrap_or_default();
                        let status = StageStatus::Failed(format!("{err:#}"));
                        let _ = self
                            .events
                            .send(ChainEvent::Status(stage.config.id, status));
                    }
                }
                if let Body::Ready(processor) = &stage.body {
                    reduction = processor.reduction();
                    let slow = processor.slow();
                    if slow != stage.slow {
                        stage.slow = slow;
                        let status = if slow {
                            StageStatus::Slow
                        } else {
                            StageStatus::Ready
                        };
                        let _ = self
                            .events
                            .send(ChainEvent::Status(stage.config.id, status));
                    }
                }
            }
            if let Ok(mut levels) = self.levels.lock() {
                let levels = levels.entry(stage.config.id).or_default();
                levels.input = levels.input.max(input);
                levels.reduction = reduction;
            }
        }
        audio
    }

    /// True once nothing is loading any more.
    pub fn settled(&mut self) -> bool {
        self.take_loaded();
        !self
            .stages
            .iter()
            .any(|stage| matches!(stage.body, Body::Loading))
    }
}

fn load(
    config: StageConfig,
    models_root: &Path,
    events: mpsc::Sender<ChainEvent>,
) -> Result<Box<dyn Processor>> {
    match config.kind {
        FilterKind::NoiseSuppression => {
            Ok(Box::new(Cleaner::load(models_root, noise_level(&config))?))
        }
        FilterKind::VoiceLock => Ok(Box::new(VoiceLock::load(models_root, config.sample)?)),
        FilterKind::Plugin => {
            let plugin = config.plugin.context("no plugin was chosen")?;
            let id = config.id;
            let remote = RemotePlugin::load(&plugin, config.state, {
                let events = events.clone();
                move |event| {
                    let _ = events.send(match event {
                        Event::Changed(values) => ChainEvent::Values(id, values),
                        Event::State(state) => ChainEvent::State(id, state),
                    });
                }
            })?;
            let _ = events.send(ChainEvent::Plugin(id, remote.info().clone()));
            Ok(Box::new(remote))
        }
        _ => Err(anyhow!("nothing to load")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upsampler_keeps_voice_and_makes_up_nothing_above() {
        let tone = |hz: f32, rate: f32, n: usize| -> Vec<f32> {
            (0..n)
                .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate).sin())
                .collect()
        };
        let level = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        // 1 kHz comes out as 1 kHz, as loud and on time.
        let mut up = Upsampler::new();
        let out = up.run(&tone(1000.0, 16000.0, 1600));
        let expected = tone(1000.0, 48000.0, 4800);
        let late = Upsampler::DELAY;
        let error: Vec<f32> = (1000..4000).map(|i| out[i] - expected[i - late]).collect();
        assert!(level(&error) < 0.01, "{}", level(&error));
        // 6 kHz makes no mirror at 10 kHz, where linear resampling would.
        let mut up = Upsampler::new();
        let out = up.run(&tone(6000.0, 16000.0, 1600));
        let mirror: f32 = {
            let (mut re, mut im) = (0f32, 0f32);
            for (i, v) in out[600..4200].iter().enumerate() {
                let phase = std::f32::consts::TAU * 10000.0 * i as f32 / 48000.0;
                re += v * phase.cos();
                im += v * phase.sin();
            }
            (re * re + im * im).sqrt() * 2.0 / 3600.0
        };
        assert!(mirror < 0.01, "{mirror}");
    }

    fn chain(config: ChainConfig) -> (Chain, mpsc::Receiver<ChainEvent>, Levels) {
        let (events, received) = mpsc::channel();
        let levels = Levels::default();
        let mut chain = Chain::new(Path::new("/nonexistent"), events, levels.clone());
        chain.command(ChainCommand::Configure(config));
        (chain, received, levels)
    }

    #[test]
    fn stages_apply_in_order_and_can_change() {
        let mut config = ChainConfig {
            enabled: true,
            stages: Vec::new(),
            ..ChainConfig::default()
        };
        let volume = config.add(FilterKind::Volume);
        volume.params.insert("gain".into(), 20.0);
        let volume = volume.id;
        config
            .add(FilterKind::Limiter)
            .params
            .insert("ceiling".into(), -6.0);
        let (mut chain, _, levels) = chain(config.clone());
        let loudest = |chain: &mut Chain| {
            let mut out = Vec::new();
            for _ in 0..40 {
                out = chain.process(&[0.1; 480]);
            }
            out.iter().fold(0f32, |m, s| m.max(s.abs()))
        };
        assert!((loudest(&mut chain) - 0.501).abs() < 0.01);
        assert!(levels.lock().unwrap()[&2].input > 0.9);

        // The other way round, nothing holds the volume back.
        config.shift(volume, true);
        chain.command(ChainCommand::Configure(config.clone()));
        assert!(loudest(&mut chain) > 0.99);

        config.stage_mut(volume).unwrap().enabled = false;
        chain.command(ChainCommand::Configure(config.clone()));
        assert!((loudest(&mut chain) - 0.1).abs() < 0.001);
        config.enabled = false;
        chain.command(ChainCommand::Configure(config));
        assert_eq!(chain.process(&[0.9; 10]), [0.9; 10]);
    }

    #[test]
    fn a_stage_that_cannot_load_lets_sound_through() {
        let (mut chain, events, _) = chain(Recipe::Company.build());
        while !chain.settled() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(events
            .try_iter()
            .any(|e| matches!(e, ChainEvent::Status(1, StageStatus::Failed(_)))));
        let out: usize = (0..10).map(|_| chain.process(&[0.1; 480]).len()).sum();
        assert_eq!(out, 4800);
    }

    #[test]
    fn configurations_survive_being_saved() {
        let mut config = Recipe::Broadcast.build();
        config.add_plugin(PluginRef {
            format: transmogrify_plugins::Format::Clap,
            path: "/usr/lib/clap/x.clap".into(),
            uid: "x".into(),
            name: "X".into(),
            vendor: String::new(),
        });
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<ChainConfig>(&text).unwrap(), config);
        assert!(!config.same_as(&Recipe::Broadcast.build()));
        config.remove(7);
        assert!(config.same_as(&Recipe::Broadcast.build()));
        // The first and last stages cannot move past the ends.
        let before = config.clone();
        config.shift(1, false);
        config.shift(6, true);
        assert_eq!(config, before);
        // Dragged: before the third, and to the end, and back.
        let ids = |config: &ChainConfig| config.stages.iter().map(|s| s.id).collect::<Vec<_>>();
        let order = ids(&config);
        config.move_to(order[0], 2);
        assert_eq!(ids(&config)[..2], [order[1], order[0]]);
        config.move_to(order[0], 0);
        assert_eq!(ids(&config), order);
        config.move_to(order[0], order.len());
        assert_eq!(ids(&config).last(), Some(&order[0]));
        config.move_to(order[0], 0);
        assert_eq!(ids(&config), order);
    }

    #[test]
    fn own_combination_is_kept() {
        let mut config = Recipe::Clean.build();
        // Choosing it changes no filter, and it stays chosen.
        config.use_own();
        assert_eq!(config.recipe(), None);
        assert!(config.same_as(&Recipe::Clean.build()));
        config.add(FilterKind::Gate);
        let own = config.stages.clone();

        config.use_recipe(Recipe::Company);
        config.use_recipe(Recipe::Broadcast);
        assert_eq!(config.recipe(), Some(Recipe::Broadcast));
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<ChainConfig>(&text).unwrap(), config);
        config.use_own();
        assert_eq!(config.stages, own);
        assert_eq!(config.recipe(), None);

        // A changed recipe becomes the user's own.
        config.use_recipe(Recipe::Noisy);
        config.remove(1);
        assert_eq!(config.recipe(), None);
    }

    #[test]
    fn the_voice_recording_is_reused() {
        let mut config = Recipe::Company.build();
        assert_eq!(config.set_voice(Some("me.wav".into())), None);
        config.use_recipe(Recipe::Clean);
        config.use_recipe(Recipe::Company);
        assert_eq!(config.stages[0].sample, Some("me.wav".into()));
        assert_eq!(config.set_voice(None), Some("me.wav".into()));
        assert_eq!(config.stages[0].sample, None);
    }
}
