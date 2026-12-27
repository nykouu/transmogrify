//! The built-in microphone filters: what they are called, what can be
//! adjusted, and the signal processing itself. All work on mono audio at
//! [`SAMPLE_RATE`].
//!
//! Names and explanations are written for people who have never used audio
//! tools. The app translates them; [`label`] marks them for that.

use std::collections::BTreeMap;
use std::f32::consts::TAU;

use serde::{Deserialize, Serialize};

use crate::SAMPLE_RATE;

const RATE: f32 = SAMPLE_RATE as f32;

/// Marks a text for translation; see the README.
const fn label(text: &'static str) -> &'static str {
    text
}

/// Every kind of stage the processing chain can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FilterKind {
    Volume,
    NoiseSuppression,
    VoiceLock,
    Rumble,
    Gate,
    Tone,
    DeEsser,
    Compressor,
    AutoVolume,
    Limiter,
    Plugin,
}

/// Something that can be adjusted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamSpec {
    pub key: &'static str,
    pub name: &'static str,
    /// One plain sentence; may be empty.
    pub help: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub step: f32,
    /// "dB", "%", "Hz", "ms" or "".
    pub unit: &'static str,
    /// Shown only under Advanced.
    pub advanced: bool,
    /// Named choices instead of a range; the value is the index.
    pub choices: &'static [&'static str],
}

const fn param(
    key: &'static str,
    name: &'static str,
    help: &'static str,
    range: (f32, f32, f32, f32),
    unit: &'static str,
    advanced: bool,
) -> ParamSpec {
    ParamSpec {
        key,
        name,
        help,
        min: range.0,
        max: range.1,
        default: range.2,
        step: range.3,
        unit,
        advanced,
        choices: &[],
    }
}

/// The settings of one stage by [`ParamSpec::key`]. Missing ones have their
/// default.
pub type Params = BTreeMap<String, f32>;

impl FilterKind {
    /// The built-in filters, in the order they usually make sense.
    pub const BUILT_IN: [Self; 10] = [
        Self::Volume,
        Self::NoiseSuppression,
        Self::VoiceLock,
        Self::Rumble,
        Self::Gate,
        Self::Tone,
        Self::DeEsser,
        Self::Compressor,
        Self::AutoVolume,
        Self::Limiter,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Volume => label("Microphone Volume"),
            Self::NoiseSuppression => label("Noise Suppression"),
            Self::VoiceLock => label("Voice Lock"),
            Self::Rumble => label("Rumble Filter"),
            Self::Gate => label("Noise Gate"),
            Self::Tone => label("Tone"),
            Self::DeEsser => label("De-Esser"),
            Self::Compressor => label("Compressor"),
            Self::AutoVolume => label("Auto Volume"),
            Self::Limiter => label("Limiter"),
            Self::Plugin => label("Plugin"),
        }
    }

    /// What it does, for someone who does not know the name.
    pub fn summary(self) -> &'static str {
        match self {
            Self::Volume => label("Makes the microphone louder or quieter"),
            Self::NoiseSuppression => label("Removes fans, keyboards and other noise"),
            Self::VoiceLock => label("Keeps your voice and removes other people’s"),
            Self::Rumble => label("Removes deep rumble from desks, traffic and wind"),
            Self::Gate => label("Goes silent while you are not talking"),
            Self::Tone => label("Makes your voice warmer, clearer or brighter"),
            Self::DeEsser => label("Softens sharp S and T sounds"),
            Self::Compressor => label("Evens out loud and quiet words"),
            Self::AutoVolume => label("Keeps your voice equally loud when you move or speak up"),
            Self::Limiter => label("Stops shouting and laughing from distorting"),
            Self::Plugin => label("An installed audio plugin"),
        }
    }

    pub fn params(self) -> &'static [ParamSpec] {
        const VOLUME: &[ParamSpec] = &[param(
            "gain",
            label("Volume"),
            "",
            (-24.0, 24.0, 0.0, 0.5),
            "dB",
            false,
        )];
        const NOISE: &[ParamSpec] = &[
            ParamSpec {
                choices: &[label("Normal"), label("Strong")],
                ..param(
                    "level",
                    label("Strength"),
                    label("Strong also ignores people talking in the background"),
                    (0.0, 1.0, 1.0, 1.0),
                    "",
                    false,
                )
            },
            param(
                "depth",
                label("Background Voice Cutoff"),
                label("Strong removes voices this much quieter than yours"),
                (8.0, 30.0, 15.0, 1.0),
                "dB",
                true,
            ),
        ];
        const RUMBLE: &[ParamSpec] = &[param(
            "frequency",
            label("Cut Below"),
            label("Higher removes more, but thins out deep voices"),
            (40.0, 250.0, 80.0, 5.0),
            "Hz",
            false,
        )];
        const GATE: &[ParamSpec] = &[
            param(
                "threshold",
                label("Cut Sounds Below"),
                label("Set it just above the level shown while you are silent"),
                (-70.0, -15.0, -45.0, 1.0),
                "dB",
                false,
            ),
            param(
                "reduction",
                label("Reduction"),
                label("How much quieter the background gets"),
                (6.0, 80.0, 60.0, 1.0),
                "dB",
                true,
            ),
            param(
                "hold",
                label("Hold"),
                label("Stays open this long after you stop, so word endings are kept"),
                (20.0, 1000.0, 250.0, 10.0),
                "ms",
                true,
            ),
            param(
                "release",
                label("Fade Out"),
                "",
                (10.0, 1000.0, 120.0, 10.0),
                "ms",
                true,
            ),
        ];
        const TONE: &[ParamSpec] = &[
            param(
                "bass",
                label("Bass"),
                label("Warmth and depth"),
                (-12.0, 12.0, 0.0, 0.5),
                "dB",
                false,
            ),
            param(
                "clarity",
                label("Clarity"),
                label("Easier to understand"),
                (-12.0, 12.0, 0.0, 0.5),
                "dB",
                false,
            ),
            param(
                "treble",
                label("Treble"),
                label("Crisp and airy"),
                (-12.0, 12.0, 0.0, 0.5),
                "dB",
                false,
            ),
        ];
        const DE_ESSER: &[ParamSpec] = &[
            param(
                "amount",
                label("Amount"),
                "",
                (0.0, 100.0, 50.0, 1.0),
                "%",
                false,
            ),
            param(
                "frequency",
                label("Frequency"),
                label("Where the sharpness starts"),
                (3000.0, 10000.0, 5500.0, 100.0),
                "Hz",
                true,
            ),
        ];
        const COMPRESSOR: &[ParamSpec] = &[
            param(
                "amount",
                label("Amount"),
                label("Sets the advanced values for you"),
                (0.0, 100.0, 40.0, 1.0),
                "%",
                false,
            ),
            param(
                "threshold",
                label("Threshold"),
                label("Anything louder is turned down"),
                (-60.0, 0.0, -24.0, 1.0),
                "dB",
                true,
            ),
            param(
                "ratio",
                label("Ratio"),
                label("How strongly it is turned down"),
                (1.0, 20.0, 3.0, 0.1),
                ":1",
                true,
            ),
            param(
                "attack",
                label("Attack"),
                label("How quickly it reacts"),
                (0.1, 100.0, 5.0, 0.1),
                "ms",
                true,
            ),
            param(
                "release",
                label("Release"),
                label("How quickly it lets go"),
                (10.0, 1000.0, 120.0, 10.0),
                "ms",
                true,
            ),
            param(
                "makeup",
                label("Make-Up Volume"),
                label("Brings the result back up"),
                (0.0, 24.0, 6.0, 0.5),
                "dB",
                true,
            ),
        ];
        const AUTO_VOLUME: &[ParamSpec] = &[
            param(
                "target",
                label("Loudness"),
                "",
                (-36.0, -10.0, -20.0, 1.0),
                "dB",
                false,
            ),
            param(
                "boost",
                label("Most Boost"),
                label("Limits how far a quiet voice is turned up"),
                (0.0, 30.0, 15.0, 1.0),
                "dB",
                true,
            ),
        ];
        const LIMITER: &[ParamSpec] = &[param(
            "ceiling",
            label("Loudest Allowed"),
            "",
            (-18.0, 0.0, -2.0, 0.5),
            "dB",
            false,
        )];
        match self {
            Self::Volume => VOLUME,
            Self::NoiseSuppression => NOISE,
            Self::Rumble => RUMBLE,
            Self::Gate => GATE,
            Self::Tone => TONE,
            Self::DeEsser => DE_ESSER,
            Self::Compressor => COMPRESSOR,
            Self::AutoVolume => AUTO_VOLUME,
            Self::Limiter => LIMITER,
            Self::VoiceLock | Self::Plugin => &[],
        }
    }

    /// The value of a setting, or its default.
    pub fn value(self, params: &Params, key: &str) -> f32 {
        let Some(spec) = self.params().iter().find(|spec| spec.key == key) else {
            return 0.0;
        };
        params
            .get(key)
            .copied()
            .filter(|value| value.is_finite())
            .unwrap_or(spec.default)
            .clamp(spec.min, spec.max)
    }

    /// Changes a setting. The compressor's simple control sets the detailed
    /// ones as well.
    pub fn set(self, params: &mut Params, key: &str, value: f32) {
        params.insert(key.to_string(), value);
        if self == Self::Compressor && key == "amount" {
            let amount = value.clamp(0.0, 100.0) / 100.0;
            let threshold = -14.0 - 26.0 * amount;
            let ratio = 1.2 + 4.8 * amount;
            // Speech peaks around -12 dB; bring those back.
            let reduction = (-12.0 - threshold) * (1.0 - 1.0 / ratio);
            params.insert("threshold".into(), threshold.round());
            params.insert("ratio".into(), (ratio * 10.0).round() / 10.0);
            params.insert("makeup".into(), (reduction * 2.0).round() / 2.0);
        }
    }
}

/// One of the simple filters.
pub trait Filter: Send {
    fn process(&mut self, samples: &mut [f32]);
    fn set(&mut self, params: &Params);
    /// How much it turns the sound down at the moment, in dB.
    fn reduction(&self) -> f32 {
        0.0
    }
}

/// Creates one of the simple filters; `None` for kinds that need a model or
/// a plugin.
pub fn create(kind: FilterKind, params: &Params) -> Option<Box<dyn Filter>> {
    let mut filter: Box<dyn Filter> = match kind {
        FilterKind::Volume => Box::new(Volume::default()),
        FilterKind::Rumble => Box::<Rumble>::default(),
        FilterKind::Gate => Box::<Gate>::default(),
        FilterKind::Tone => Box::<Tone>::default(),
        FilterKind::DeEsser => Box::<DeEsser>::default(),
        FilterKind::Compressor => Box::<Compressor>::default(),
        FilterKind::AutoVolume => Box::<AutoVolume>::default(),
        FilterKind::Limiter => Box::new(Limiter::default()),
        FilterKind::NoiseSuppression | FilterKind::VoiceLock | FilterKind::Plugin => return None,
    };
    filter.set(params);
    Some(filter)
}

fn from_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub(crate) fn to_db(value: f32) -> f32 {
    20.0 * value.max(1e-6).log10()
}

/// Per-sample factor of a smoothing that takes about `ms`.
fn smoothing(ms: f32) -> f32 {
    (-1.0 / (ms.max(0.01) * 0.001 * RATE)).exp()
}

/// A second-order filter (after the Audio EQ Cookbook).
#[derive(Clone, Copy, Default)]
pub(crate) struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    /// Takes new coefficients but keeps the state, so changes do not click.
    fn retune(&mut self, b: [f32; 3], a: [f32; 3]) {
        self.b = b.map(|value| value / a[0]);
        self.a = [a[1] / a[0], a[2] / a[0]];
    }

    pub(crate) fn high_pass(&mut self, frequency: f32, q: f32) {
        let (sin, cos) = (TAU * frequency / RATE).sin_cos();
        let alpha = sin / (2.0 * q);
        self.retune(
            [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        );
    }

    pub(crate) fn low_pass(&mut self, frequency: f32, q: f32) {
        let (sin, cos) = (TAU * frequency / RATE).sin_cos();
        let alpha = sin / (2.0 * q);
        self.retune(
            [(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        );
    }

    fn peak(&mut self, frequency: f32, q: f32, db: f32) {
        let a = 10f32.powf(db / 40.0);
        let (sin, cos) = (TAU * frequency / RATE).sin_cos();
        let alpha = sin / (2.0 * q);
        self.retune(
            [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        );
    }

    /// Raises or lowers everything below (`low`) or above a frequency.
    fn shelf(&mut self, frequency: f32, db: f32, low: bool) {
        let a = 10f32.powf(db / 40.0);
        let (sin, cos) = (TAU * frequency / RATE).sin_cos();
        // The high shelf is the low shelf mirrored.
        let cos = if low { cos } else { -cos };
        let root = 2.0 * a.sqrt() * sin / 2.0 * std::f32::consts::SQRT_2;
        let sign = if low { 1.0 } else { -1.0 };
        self.retune(
            [
                a * ((a + 1.0) - (a - 1.0) * cos + root),
                sign * 2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - root),
            ],
            [
                (a + 1.0) + (a - 1.0) * cos + root,
                sign * -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - root,
            ],
        );
    }

    pub(crate) fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

struct Volume {
    gain: f32,
    target: f32,
}

impl Default for Volume {
    fn default() -> Self {
        Self {
            gain: 1.0,
            target: 1.0,
        }
    }
}

impl Filter for Volume {
    fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            self.gain += (self.target - self.gain) * 0.002;
            *sample *= self.gain;
        }
    }
    fn set(&mut self, params: &Params) {
        self.target = from_db(FilterKind::Volume.value(params, "gain"));
    }
}

#[derive(Default)]
struct Rumble {
    stages: [Biquad; 2],
}

impl Filter for Rumble {
    fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.stages.iter_mut().fold(*sample, |x, s| s.run(x));
        }
    }
    fn set(&mut self, params: &Params) {
        let frequency = FilterKind::Rumble.value(params, "frequency");
        // Together a fourth-order Butterworth filter.
        self.stages[0].high_pass(frequency, 0.541);
        self.stages[1].high_pass(frequency, 1.307);
    }
}

#[derive(Default)]
struct Gate {
    threshold: f32,
    floor: f32,
    hold: u32,
    release: f32,
    envelope: f32,
    left: u32,
    gain: f32,
}

impl Filter for Gate {
    fn process(&mut self, samples: &mut [f32]) {
        let fall = smoothing(10.0);
        let attack = smoothing(1.5);
        for sample in samples {
            self.envelope = sample.abs().max(self.envelope * fall);
            // Once open, it takes a little less to stay open.
            let threshold = if self.left > 0 {
                self.threshold * 0.63
            } else {
                self.threshold
            };
            if self.envelope > threshold {
                self.left = self.hold.max(1);
            } else {
                self.left = self.left.saturating_sub(1);
            }
            let (target, speed) = if self.left > 0 {
                (1.0, attack)
            } else {
                (self.floor, self.release)
            };
            self.gain = target + (self.gain - target) * speed;
            *sample *= self.gain;
        }
    }
    fn set(&mut self, params: &Params) {
        let value = |key| FilterKind::Gate.value(params, key);
        self.threshold = from_db(value("threshold"));
        self.floor = from_db(-value("reduction"));
        self.hold = (value("hold") * 0.001 * RATE) as u32;
        self.release = smoothing(value("release") / 3.0);
    }
    fn reduction(&self) -> f32 {
        -to_db(self.gain)
    }
}

#[derive(Default)]
struct Tone {
    bands: [Biquad; 3],
}

impl Filter for Tone {
    fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.bands.iter_mut().fold(*sample, |x, b| b.run(x));
        }
    }
    fn set(&mut self, params: &Params) {
        let value = |key| FilterKind::Tone.value(params, key);
        self.bands[0].shelf(200.0, value("bass"), true);
        self.bands[1].peak(2800.0, 0.8, value("clarity"));
        self.bands[2].shelf(8000.0, value("treble"), false);
    }
}

#[derive(Default)]
struct DeEsser {
    amount: f32,
    /// A crossover whose halves add up to the original loudness.
    low: [Biquad; 2],
    high: [Biquad; 2],
    sharp: f32,
    whole: f32,
    gain: f32,
}

impl Filter for DeEsser {
    fn process(&mut self, samples: &mut [f32]) {
        let follow = smoothing(4.0);
        for sample in samples {
            let soft = self.low.iter_mut().fold(*sample, |x, s| s.run(x));
            let sharp = self.high.iter_mut().fold(*sample, |x, s| s.run(x));
            self.sharp = sharp * sharp + (self.sharp - sharp * sharp) * follow;
            self.whole = *sample * *sample + (self.whole - *sample * *sample) * follow;
            // The share of sharp sound: near 1 in an S, near 0 in vowels.
            let share = self.sharp / (self.whole + 1e-9);
            let excess = ((share - 0.25) / 0.5).clamp(0.0, 1.0);
            let target = 1.0 - self.amount * excess;
            self.gain += (target - self.gain) * 0.02;
            *sample = soft + sharp * self.gain;
        }
    }
    fn set(&mut self, params: &Params) {
        let value = |key| FilterKind::DeEsser.value(params, key);
        self.amount = value("amount") / 100.0 * 0.9;
        for stage in &mut self.low {
            stage.low_pass(value("frequency"), std::f32::consts::FRAC_1_SQRT_2);
        }
        for stage in &mut self.high {
            stage.high_pass(value("frequency"), std::f32::consts::FRAC_1_SQRT_2);
        }
        if self.gain == 0.0 {
            self.gain = 1.0;
        }
    }
    fn reduction(&self) -> f32 {
        -to_db(self.gain)
    }
}

#[derive(Default)]
struct Compressor {
    threshold: f32,
    slope: f32,
    attack: f32,
    release: f32,
    makeup: f32,
    envelope: f32,
    /// Current reduction in dB.
    reduction: f32,
}

impl Filter for Compressor {
    fn process(&mut self, samples: &mut [f32]) {
        const KNEE: f32 = 6.0;
        let fall = smoothing(15.0);
        for sample in samples {
            self.envelope = sample.abs().max(self.envelope * fall);
            let over = to_db(self.envelope) - self.threshold;
            let wanted = if over <= -KNEE / 2.0 {
                0.0
            } else if over < KNEE / 2.0 {
                self.slope * (over + KNEE / 2.0).powi(2) / (2.0 * KNEE)
            } else {
                self.slope * over
            };
            let speed = if wanted > self.reduction {
                self.attack
            } else {
                self.release
            };
            self.reduction = wanted + (self.reduction - wanted) * speed;
            *sample *= from_db(self.makeup - self.reduction);
        }
    }
    fn set(&mut self, params: &Params) {
        let value = |key| FilterKind::Compressor.value(params, key);
        self.threshold = value("threshold");
        self.slope = 1.0 - 1.0 / value("ratio");
        self.attack = smoothing(value("attack"));
        self.release = smoothing(value("release"));
        self.makeup = value("makeup");
    }
    fn reduction(&self) -> f32 {
        self.reduction
    }
}

#[derive(Default)]
struct AutoVolume {
    target: f32,
    boost: f32,
    /// Mean power of the current 20 ms.
    sum: f32,
    count: usize,
    /// Usual level of speech in dB; `None` until some was heard.
    level: Option<f32>,
    wanted: f32,
    gain: f32,
}

impl Filter for AutoVolume {
    fn process(&mut self, samples: &mut [f32]) {
        const FRAME: usize = SAMPLE_RATE as usize / 50;
        // dB per sample: up slowly, down quickly.
        let (up, down) = (3.0 / RATE, 12.0 / RATE);
        for sample in samples {
            self.sum += *sample * *sample;
            self.count += 1;
            if self.count == FRAME {
                let db = 10.0 * (self.sum / FRAME as f32 + 1e-10).log10();
                (self.sum, self.count) = (0.0, 0);
                // Pauses say nothing about how loud the voice is.
                let level = self.level.unwrap_or(db);
                if db > -55.0 && db > level - 12.0 {
                    let speed = if db > level { 0.06 } else { 0.02 };
                    let level = level + (db - level) * speed;
                    self.level = Some(level);
                    self.wanted = (self.target - level).clamp(-24.0, self.boost);
                }
            }
            self.gain += (self.wanted - self.gain).clamp(-down, up);
            *sample *= from_db(self.gain);
        }
    }
    fn set(&mut self, params: &Params) {
        self.target = FilterKind::AutoVolume.value(params, "target");
        self.boost = FilterKind::AutoVolume.value(params, "boost");
        if let Some(level) = self.level {
            self.wanted = (self.target - level).clamp(-24.0, self.boost);
        }
    }
    fn reduction(&self) -> f32 {
        -self.gain
    }
}

struct Limiter {
    ceiling: f32,
    /// Sound on its way through, so that the gain is down before a peak.
    delay: std::collections::VecDeque<f32>,
    hold: usize,
    target: f32,
    gain: f32,
}

/// 2 ms.
const LOOKAHEAD: usize = SAMPLE_RATE as usize / 500;

impl Default for Limiter {
    fn default() -> Self {
        Self {
            ceiling: 1.0,
            delay: std::iter::repeat_n(0.0, LOOKAHEAD).collect(),
            hold: 0,
            target: 1.0,
            gain: 1.0,
        }
    }
}

impl Filter for Limiter {
    fn process(&mut self, samples: &mut [f32]) {
        let release = smoothing(80.0);
        for sample in samples {
            let needed = (self.ceiling / sample.abs().max(1e-6)).min(1.0);
            if needed <= self.target {
                self.target = needed;
                self.hold = LOOKAHEAD * 2;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.target = needed + (self.target - needed) * release;
            }
            let speed = if self.target < self.gain { 0.06 } else { 1.0 };
            self.gain += (self.target - self.gain) * speed;
            self.delay.push_back(*sample);
            let out = self.delay.pop_front().unwrap_or(0.0) * self.gain;
            *sample = out.clamp(-self.ceiling, self.ceiling);
        }
    }
    fn set(&mut self, params: &Params) {
        self.ceiling = from_db(FilterKind::Limiter.value(params, "ceiling"));
    }
    fn reduction(&self) -> f32 {
        -to_db(self.gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frequency: f32, db: f32, seconds: f32) -> Vec<f32> {
        (0..(seconds * RATE) as usize)
            .map(|i| from_db(db) * (TAU * frequency * i as f32 / RATE).sin())
            .collect()
    }

    /// Peak in dB over the last quarter.
    fn peak(samples: &[f32]) -> f32 {
        let tail = &samples[samples.len() * 3 / 4..];
        to_db(tail.iter().fold(0.0, |peak: f32, s| peak.max(s.abs())))
    }

    fn run(kind: FilterKind, settings: &[(&str, f32)], mut samples: Vec<f32>) -> Vec<f32> {
        let mut params = Params::new();
        for (key, value) in settings {
            kind.set(&mut params, key, *value);
        }
        let mut filter = create(kind, &params).unwrap();
        for chunk in samples.chunks_mut(777) {
            filter.process(chunk);
        }
        samples
    }

    #[track_caller]
    fn near(a: f32, b: f32, tolerance: f32) {
        assert!((a - b).abs() <= tolerance, "{a} is not near {b}");
    }

    #[test]
    fn volume_and_rumble() {
        let out = run(
            FilterKind::Volume,
            &[("gain", 6.0)],
            tone(500.0, -20.0, 1.0),
        );
        near(peak(&out), -14.0, 0.2);
        let rumble = |frequency| {
            peak(&run(
                FilterKind::Rumble,
                &[("frequency", 80.0)],
                tone(frequency, -20.0, 1.0),
            ))
        };
        assert!(rumble(30.0) < -50.0);
        near(rumble(80.0), -23.0, 0.5);
        near(rumble(400.0), -20.0, 0.2);
    }

    #[test]
    fn tone_controls_move_the_right_sounds() {
        let gain = |key, frequency| {
            peak(&run(
                FilterKind::Tone,
                &[(key, 6.0)],
                tone(frequency, -20.0, 1.0),
            )) + 20.0
        };
        near(gain("bass", 60.0), 6.0, 0.6);
        near(gain("bass", 3000.0), 0.0, 0.3);
        near(gain("clarity", 2800.0), 6.0, 0.3);
        near(gain("clarity", 100.0), 0.0, 0.3);
        near(gain("treble", 16000.0), 6.0, 0.8);
        near(gain("treble", 500.0), 0.0, 0.3);
    }

    #[test]
    fn gate_opens_for_speech_and_closes_for_noise() {
        let settings = [("threshold", -45.0), ("reduction", 40.0)];
        near(
            peak(&run(FilterKind::Gate, &settings, tone(300.0, -30.0, 1.0))),
            -30.0,
            0.2,
        );
        near(
            peak(&run(FilterKind::Gate, &settings, tone(300.0, -55.0, 1.0))),
            -95.0,
            1.0,
        );
        // It stays open through a pause shorter than the hold time.
        let mut samples = tone(300.0, -20.0, 0.5);
        samples.extend(tone(300.0, -55.0, 0.15));
        let out = run(FilterKind::Gate, &settings, samples);
        near(peak(&out[out.len() - 4800..]), -55.0, 0.5);
    }

    #[test]
    fn compressor_narrows_the_gap() {
        let level = |db| {
            peak(&run(
                FilterKind::Compressor,
                &[("amount", 60.0)],
                tone(300.0, db, 2.0),
            ))
        };
        let gap = level(-6.0) - level(-26.0);
        assert!((3.0..13.0).contains(&gap), "{gap}");
        // Normal speech peaks come out about as loud as before.
        near(level(-12.0), -12.0, 2.0);
    }

    #[test]
    fn auto_volume_reaches_its_target() {
        for db in [-30.0, -12.0] {
            let out = run(
                FilterKind::AutoVolume,
                &[("target", -20.0)],
                tone(300.0, db, 12.0),
            );
            // A sine's loudness is 3 dB below its peak.
            near(peak(&out) - 3.0, -20.0, 1.0);
        }
        // Silence is not turned up.
        let out = run(FilterKind::AutoVolume, &[], tone(300.0, -70.0, 5.0));
        near(peak(&out), -70.0, 0.5);
    }

    #[test]
    fn limiter_never_exceeds_the_ceiling() {
        let mut samples = tone(300.0, -30.0, 0.3);
        samples.extend(tone(300.0, 10.0, 0.3));
        let out = run(FilterKind::Limiter, &[("ceiling", -3.0)], samples);
        let most = out.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(to_db(most) <= -2.99);
        near(peak(&out), -3.0, 0.5);
        near(
            peak(&run(FilterKind::Limiter, &[], tone(300.0, -12.0, 1.0))),
            -12.0,
            0.1,
        );
    }

    #[test]
    fn de_esser_only_touches_sharp_sounds() {
        let out = |frequency| {
            peak(&run(
                FilterKind::DeEsser,
                &[("amount", 100.0)],
                tone(frequency, -20.0, 1.0),
            ))
        };
        assert!(out(8000.0) < -27.0, "{}", out(8000.0));
        near(out(400.0), -20.0, 0.2);
    }

    #[test]
    fn settings_outside_their_range_are_contained() {
        let mut params = Params::new();
        params.insert("threshold".into(), f32::NAN);
        assert_eq!(FilterKind::Gate.value(&params, "threshold"), -45.0);
        params.insert("threshold".into(), 900.0);
        assert_eq!(FilterKind::Gate.value(&params, "threshold"), -15.0);
        for kind in FilterKind::BUILT_IN {
            for spec in kind.params() {
                assert!(spec.min <= spec.default && spec.default <= spec.max);
            }
        }
    }
}
