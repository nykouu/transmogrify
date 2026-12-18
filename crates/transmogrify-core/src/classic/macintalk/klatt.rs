//! The Klatt cascade/parallel formant synthesizer (Klatt 1980, with the
//! KLGLOTT88 source of Klatt & Klatt 1990): control frames in, samples out.
//! Ported from Whackintalk's `synth/` and `dsp/`.

use std::f64::consts::PI;

/// Milliseconds per control frame.
pub const FRAME_MS: f64 = 5.0;

/// The sixth parallel resonator is fixed; it only shapes sibilant hiss.
const F6: f64 = 4900.0;
const B6: f64 = 1000.0;

// What each slot of a [`Frame`] holds. Amplitudes are in dB, Klatt's way:
// 0 is off, 60 is unity.
pub const F0: usize = 0;
pub const AV: usize = 1;
pub const AH: usize = 2;
pub const AF: usize = 3;
pub const F1: usize = 4;
pub const F2: usize = 5;
pub const F3: usize = 6;
pub const F4: usize = 7;
pub const F5: usize = 8;
pub const B1: usize = 9;
pub const B2: usize = 10;
pub const B3: usize = 11;
pub const B4: usize = 12;
pub const B5: usize = 13;
pub const FNP: usize = 14;
pub const BNP: usize = 15;
pub const FNZ: usize = 16;
pub const BNZ: usize = 17;
pub const A2: usize = 18;
pub const A3: usize = 19;
pub const A4: usize = 20;
pub const A5: usize = 21;
pub const A6: usize = 22;
pub const AB: usize = 23;
/// Glottal open quotient, 0.15..0.9; higher is breathier.
pub const OQ: usize = 24;
/// Corner of the source's spectral tilt low-pass, Hz.
pub const TILT: usize = 25;
const SLOTS: usize = 26;

/// Amplitudes glide faster than formants.
const AMPLITUDES: [usize; 9] = [AV, AH, AF, A2, A3, A4, A5, A6, AB];

/// One snapshot of every control of the synthesizer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame(pub [f64; SLOTS]);

impl Default for Frame {
    /// A neutral schwa-like frame; phone targets override parts of it.
    fn default() -> Self {
        let mut f = [0.0; SLOTS];
        for (slot, value) in [
            (F1, 500.0),
            (F2, 1500.0),
            (F3, 2500.0),
            (F4, 3300.0),
            (F5, 3750.0),
            (B1, 60.0),
            (B2, 90.0),
            (B3, 150.0),
            (B4, 200.0),
            (B5, 200.0),
            (FNP, 270.0),
            (BNP, 100.0),
            (FNZ, 270.0),
            (BNZ, 100.0),
            (OQ, 0.5),
            (TILT, 5000.0),
        ] {
            f[slot] = value;
        }
        Self(f)
    }
}

impl std::ops::Index<usize> for Frame {
    type Output = f64;
    fn index(&self, slot: usize) -> &f64 {
        &self.0[slot]
    }
}

impl std::ops::IndexMut<usize> for Frame {
    fn index_mut(&mut self, slot: usize) -> &mut f64 {
        &mut self.0[slot]
    }
}

/// Between two frames: `ts` of the way for the spectrum, `ta` for loudness.
pub fn blend(a: &Frame, b: &Frame, ts: f64, ta: f64) -> Frame {
    let mut out = Frame([0.0; SLOTS]);
    for k in 0..SLOTS {
        let t = if AMPLITUDES.contains(&k) { ta } else { ts };
        out.0[k] = a.0[k] + (b.0[k] - a.0[k]) * t;
    }
    out
}

/// Klatt's dB: 0 or less is silence, 60 is unity.
fn db_to_linear(db: f64) -> f64 {
    if db <= 0.0 {
        0.0
    } else {
        10f64.powf((db - 60.0) / 20.0)
    }
}

/// Two-pole resonator with unity gain at DC.
#[derive(Default)]
struct Resonator {
    rate: f64,
    a: f64,
    b: f64,
    c: f64,
    y1: f64,
    y2: f64,
    peak_norm: f64,
}

impl Resonator {
    fn new(rate: f64) -> Self {
        Self {
            rate,
            peak_norm: 1.0,
            ..Self::default()
        }
    }

    fn set_pole(&mut self, f: f64, bw: f64) {
        let r = (-PI * bw / self.rate).exp();
        self.c = -r * r;
        self.b = 2.0 * r * (2.0 * PI * f / self.rate).cos();
        self.a = 1.0 - self.b - self.c;
        self.peak_norm = 1.0 - r;
    }

    fn step(&mut self, x: f64) -> f64 {
        let y = self.a * x + self.b * self.y1 + self.c * self.y2;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    fn step_peak(&mut self, x: f64) -> f64 {
        self.step(x) * self.peak_norm
    }
}

/// Two-zero antiresonator: the exact inverse of the matching resonator.
struct AntiResonator {
    rate: f64,
    a: f64,
    b: f64,
    c: f64,
    x1: f64,
    x2: f64,
}

impl AntiResonator {
    fn new(rate: f64) -> Self {
        Self {
            rate,
            a: 1.0,
            b: 0.0,
            c: 0.0,
            x1: 0.0,
            x2: 0.0,
        }
    }

    fn set_zero(&mut self, f: f64, bw: f64) {
        let r = (-PI * bw / self.rate).exp();
        let c = -r * r;
        let b = 2.0 * r * (2.0 * PI * f / self.rate).cos();
        let a = 1.0 - b - c;
        self.a = 1.0 / a;
        self.b = -b / a;
        self.c = -c / a;
    }

    fn step(&mut self, x: f64) -> f64 {
        let y = self.a * x + self.b * self.x1 + self.c * self.x2;
        self.x2 = self.x1;
        self.x1 = x;
        y
    }
}

/// First-order low-pass.
struct OnePole {
    rate: f64,
    y1: f64,
    k: f64,
}

impl OnePole {
    fn new(rate: f64) -> Self {
        Self {
            rate,
            y1: 0.0,
            k: 1.0,
        }
    }

    fn set_cutoff(&mut self, fc: f64) {
        self.k = if fc >= self.rate / 2.0 {
            1.0
        } else {
            1.0 - (-2.0 * PI * fc / self.rate).exp()
        };
    }

    fn step(&mut self, x: f64) -> f64 {
        self.y1 += self.k * (x - self.y1);
        self.y1
    }
}

/// KLGLOTT88 glottal flow, with Klatt's flutter.
struct Glottis {
    rate: f64,
    t: f64,
    period: f64,
    open: f64,
    phase: f64,
    flutter_time: f64,
}

impl Glottis {
    fn step(&mut self, f0: f64, oq: f64) -> f64 {
        if f0 <= 0.0 {
            self.t = 0.0;
            self.period = 0.0;
            self.phase = 0.0;
            return 0.0;
        }
        if self.t >= self.period {
            self.t = 0.0;
            self.period = self.rate / f0;
            self.open = (oq.clamp(0.15, 0.9) * self.period).floor().max(1.0);
        }
        let n = self.t;
        self.t += 1.0;
        if n >= self.open {
            self.phase = 0.0;
            return 0.0;
        }
        let x = n / self.open;
        self.phase = x;
        6.75 * x * x * (1.0 - x)
    }

    fn flutter(&mut self, amount: f64) -> f64 {
        let t = self.flutter_time;
        self.flutter_time += 1.0 / self.rate;
        if amount <= 0.0 {
            return 1.0;
        }
        let w =
            (2.0 * PI * 12.7 * t).sin() + (2.0 * PI * 7.1 * t).sin() + (2.0 * PI * 4.7 * t).sin();
        1.0 + amount * 0.01 * w / 3.0
    }
}

/// Seeded xorshift noise, so the same text always sounds the same.
struct Noise(u32);

impl Noise {
    fn step(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }
}

const ASPIRATION_GAIN_DB: f64 = -16.0;
const FRICATION_GAIN_DB: f64 = -14.0;
const ASPIRATION_CUTOFF_HZ: f64 = 2200.0;
pub const DEFAULT_SEED: u32 = 0x9e37_79b9;

pub struct Synth {
    glottis: Glottis,
    noise: Noise,
    nasal_pole: Resonator,
    nasal_zero: AntiResonator,
    cascade: [Resonator; 5],
    parallel: [Resonator; 5],
    tilt: OnePole,
    aspiration_shape: OnePole,
    radiation: f64,
    flutter: f64,
    aspiration_gain: f64,
    frication_gain: f64,
}

impl Synth {
    pub fn new(rate: f64, flutter: f64, seed: u32) -> Self {
        let mut aspiration_shape = OnePole::new(rate);
        aspiration_shape.set_cutoff(ASPIRATION_CUTOFF_HZ);
        Self {
            glottis: Glottis {
                rate,
                t: 0.0,
                period: 0.0,
                open: 0.0,
                phase: 0.0,
                flutter_time: 0.0,
            },
            noise: Noise(if seed == 0 { 1 } else { seed }),
            nasal_pole: Resonator::new(rate),
            nasal_zero: AntiResonator::new(rate),
            cascade: std::array::from_fn(|_| Resonator::new(rate)),
            parallel: std::array::from_fn(|_| Resonator::new(rate)),
            tilt: OnePole::new(rate),
            aspiration_shape,
            radiation: 0.0,
            flutter,
            aspiration_gain: 10f64.powf(ASPIRATION_GAIN_DB / 20.0),
            frication_gain: 10f64.powf(FRICATION_GAIN_DB / 20.0),
        }
    }

    /// Renders `frames`, `per_frame` samples each, onto `out`.
    pub fn render(&mut self, frames: &[Frame], per_frame: usize, out: &mut Vec<f32>) {
        out.reserve(frames.len() * per_frame);
        for frame in frames {
            self.apply(frame);
            let av = db_to_linear(frame[AV]);
            let ah = db_to_linear(frame[AH]) * self.aspiration_gain;
            let af = db_to_linear(frame[AF]) * self.frication_gain;
            let [a2, a3, a4, a5, a6, ab] = [A2, A3, A4, A5, A6, AB].map(|k| db_to_linear(frame[k]));
            let voiced = frame[F0] > 0.0 && av > 0.0;
            for _ in 0..per_frame {
                let f0 = if frame[F0] > 0.0 {
                    frame[F0] * self.glottis.flutter(self.flutter)
                } else {
                    0.0
                };
                let pulse = self.glottis.step(f0, frame[OQ]);
                let voicing = self.tilt.step(pulse) * av;

                let raw = self.noise.step();
                let breath = self.aspiration_shape.step(raw);
                let modulation = if voiced {
                    0.4 + 0.6 * self.glottis.phase
                } else {
                    1.0
                };
                let aspiration = breath * ah * modulation;
                let frication = raw * af * modulation;

                let mut c = voicing + aspiration;
                c = self.nasal_pole.step(c);
                c = self.nasal_zero.step(c);
                for r in &mut self.cascade {
                    c = r.step(c);
                }

                let mut p = frication * ab;
                p += a2 * self.parallel[0].step_peak(frication);
                p -= a3 * self.parallel[1].step_peak(frication);
                p += a4 * self.parallel[2].step_peak(frication);
                p -= a5 * self.parallel[3].step_peak(frication);
                p += a6 * self.parallel[4].step_peak(frication);

                let x = c + p;
                let y = x - self.radiation;
                self.radiation = x;
                out.push(y as f32);
            }
        }
    }

    fn apply(&mut self, f: &Frame) {
        self.nasal_pole.set_pole(f[FNP], f[BNP]);
        self.nasal_zero.set_zero(f[FNZ], f[BNZ]);
        for (r, (freq, bw)) in
            self.cascade
                .iter_mut()
                .zip([(F5, B5), (F4, B4), (F3, B3), (F2, B2), (F1, B1)])
        {
            r.set_pole(f[freq], f[bw]);
        }
        for (r, (freq, bw)) in
            self.parallel
                .iter_mut()
                .zip([(F2, B2), (F3, B3), (F4, B4), (F5, B5)])
        {
            r.set_pole(f[freq], f[bw]);
        }
        self.parallel[4].set_pole(F6, B6);
        self.tilt.set_cutoff(f[TILT]);
    }
}

/// Scales to `target` peak, softening only the few samples that would clip.
pub fn normalise(buffer: &mut [f32], target: f64) {
    let peak = buffer.iter().fold(0f32, |p, s| p.max(s.abs()));
    if peak == 0.0 {
        return;
    }
    let g = target / f64::from(peak);
    for sample in buffer {
        let v = f64::from(*sample) * g;
        *sample = if v.abs() < 0.7 {
            v
        } else {
            v.signum() * (0.7 + 0.3 * ((v.abs() - 0.7) / 0.3).tanh())
        } as f32;
    }
}
