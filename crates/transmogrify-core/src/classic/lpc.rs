//! Texas Instruments' LPC speech chips: the TMS5100 of the 1978 Speak &
//! Spell, the TMS5110A, and the TMS5220 of the TI-99/4A and arcade games.
//!
//! The chips played speech that had been analysed beforehand into 25 ms
//! frames: a loudness, a pitch (or none, for hiss), and ten reflection
//! coefficients for a lattice filter, each picked from a small table
//! burned into the chip. Here another voice's speech is analysed the same
//! way, every value rounded to the chip's own tables, and played through an
//! emulation of the chip at its 8 kHz, so it has the chip's coarse, buzzy
//! sound.
//!
//! The tables and the chip's behaviour follow MAME's `tms5110r.hxx` and
//! `tms5220.cpp` (BSD-3-Clause; see `THIRD_PARTY_NOTICES.md`), which were
//! checked against the decapped chips. The analysis is our own.

use crate::utau::{bank::resample, pitch};

/// The chips speak at 8 kHz.
pub const RATE: u32 = 8_000;
/// Samples in a frame (25 ms), and in each of its eight interpolation steps.
pub const FRAME: usize = 200;
const STEP: usize = FRAME / 8;

/// One chip's tables.
pub struct Chip {
    pub id: &'static str,
    pub name: &'static str,
    energy: [i32; 16],
    pitch: &'static [i32],
    k: [&'static [i32]; 10],
    chirp: [u8; 52],
}

const LATER_ENERGY: [i32; 16] = [0, 1, 2, 3, 4, 6, 8, 11, 16, 23, 33, 47, 63, 85, 114, 0];
const PATENT_ENERGY: [i32; 16] = [0, 0, 1, 1, 2, 3, 5, 7, 10, 15, 21, 30, 43, 61, 86, 0];

const PATENT_PITCH: [i32; 32] = [
    0, 41, 43, 45, 47, 49, 51, 53, 55, 58, 60, 63, 66, 70, 73, 76, 79, 83, 87, 90, 94, 99, 103,
    107, 112, 118, 123, 129, 134, 140, 147, 153,
];
const PITCH_5110: [i32; 32] = [
    0, 15, 16, 17, 19, 21, 22, 25, 26, 29, 32, 36, 40, 42, 46, 50, 55, 60, 64, 68, 72, 76, 80, 84,
    86, 93, 101, 110, 120, 132, 144, 159,
];
const PITCH_5220: [i32; 64] = [
    0, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37,
    38, 39, 40, 41, 42, 44, 46, 48, 50, 52, 53, 56, 58, 60, 62, 65, 68, 70, 72, 76, 78, 80, 84, 86,
    91, 94, 98, 101, 105, 109, 114, 118, 122, 127, 132, 137, 142, 148, 153, 159,
];

const PATENT_K: [&[i32]; 10] = [
    &[
        -501, -497, -493, -488, -480, -471, -460, -446, -427, -405, -378, -344, -305, -259, -206,
        -148, -86, -21, 45, 110, 171, 227, 277, 320, 357, 388, 413, 434, 451, 464, 474, 498,
    ],
    &[
        -349, -328, -305, -280, -252, -223, -192, -158, -124, -88, -51, -14, 23, 60, 97, 133, 167,
        199, 230, 259, 286, 310, 333, 354, 372, 389, 404, 417, 429, 439, 449, 506,
    ],
    &[
        -397, -365, -327, -282, -229, -170, -104, -36, 35, 104, 169, 228, 281, 326, 364, 396,
    ],
    &[
        -369, -334, -293, -245, -191, -131, -67, -1, 64, 128, 188, 243, 291, 332, 367, 397,
    ],
    &[
        -319, -286, -250, -211, -168, -122, -74, -25, 24, 73, 121, 167, 210, 249, 285, 318,
    ],
    &[
        -290, -252, -209, -163, -114, -62, -9, 44, 97, 147, 194, 238, 278, 313, 344, 371,
    ],
    &[
        -291, -256, -216, -174, -128, -80, -31, 19, 69, 117, 163, 206, 246, 283, 316, 345,
    ],
    &[-218, -133, -38, 59, 152, 235, 305, 361],
    &[-226, -157, -82, -3, 76, 151, 220, 280],
    &[-179, -122, -61, 1, 62, 123, 179, 231],
];

const LATER_K: [&[i32]; 10] = [
    &[
        -501, -498, -497, -495, -493, -491, -488, -482, -478, -474, -469, -464, -459, -452, -445,
        -437, -412, -380, -339, -288, -227, -158, -81, -1, 80, 157, 226, 287, 337, 379, 411, 436,
    ],
    &[
        -328, -303, -274, -244, -211, -175, -138, -99, -59, -18, 24, 64, 105, 143, 180, 215, 248,
        278, 306, 331, 354, 374, 392, 408, 422, 435, 445, 455, 463, 470, 476, 506,
    ],
    &[
        -441, -387, -333, -279, -225, -171, -117, -63, -9, 45, 98, 152, 206, 260, 314, 368,
    ],
    &[
        -328, -273, -217, -161, -106, -50, 5, 61, 116, 172, 228, 283, 339, 394, 450, 506,
    ],
    &[
        -328, -282, -235, -189, -142, -96, -50, -3, 43, 90, 136, 182, 229, 275, 322, 368,
    ],
    &[
        -256, -212, -168, -123, -79, -35, 10, 54, 98, 143, 187, 232, 276, 320, 365, 409,
    ],
    &[
        -308, -260, -212, -164, -117, -69, -21, 27, 75, 122, 170, 218, 266, 314, 361, 409,
    ],
    &[-256, -161, -66, 29, 124, 219, 314, 409],
    &[-256, -176, -96, -15, 65, 146, 226, 307],
    &[-205, -132, -59, 14, 87, 160, 234, 307],
];

const PATENT_CHIRP: [u8; 52] = [
    0x00, 0x2a, 0xd4, 0x32, 0xb2, 0x12, 0x25, 0x14, 0x02, 0xe1, 0xc5, 0x02, 0x5f, 0x5a, 0x05, 0x0f,
    0x26, 0xfc, 0xa5, 0xa5, 0xd6, 0xdd, 0xdc, 0xfc, 0x25, 0x2b, 0x22, 0x21, 0x0f, 0xff, 0xf8, 0xee,
    0xed, 0xef, 0xf7, 0xf6, 0xfa, 0x00, 0x03, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];
const LATER_CHIRP: [u8; 52] = [
    0x00, 0x03, 0x0f, 0x28, 0x4c, 0x6c, 0x71, 0x50, 0x25, 0x26, 0x4c, 0x44, 0x1a, 0x32, 0x3b, 0x13,
    0x37, 0x1a, 0x25, 0x1f, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// How far each interpolation step moves towards the new frame, as a
/// shift: an eighth, an eighth, an eighth, a quarter… then all the way.
const INTERPOLATION: [u32; 8] = [3, 3, 3, 2, 2, 1, 1, 0];

pub static CHIPS: [Chip; 3] = [
    Chip {
        id: "tms5100",
        name: "TMS5100",
        energy: PATENT_ENERGY,
        pitch: &PATENT_PITCH,
        k: PATENT_K,
        chirp: PATENT_CHIRP,
    },
    Chip {
        id: "tms5110",
        name: "TMS5110A",
        energy: LATER_ENERGY,
        pitch: &PITCH_5110,
        k: LATER_K,
        chirp: LATER_CHIRP,
    },
    Chip {
        id: "tms5220",
        name: "TMS5220",
        energy: LATER_ENERGY,
        pitch: &PITCH_5220,
        k: LATER_K,
        chirp: LATER_CHIRP,
    },
];

pub fn chip(id: &str) -> Option<&'static Chip> {
    CHIPS.iter().find(|c| c.id == id)
}

/// One frame, as indexes into the chip's tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Frame {
    /// 0 is silence.
    pub energy: usize,
    /// 0 is unvoiced: hiss rather than a buzz.
    pub pitch: usize,
    pub k: [usize; 10],
}

impl Frame {
    fn silent(&self) -> bool {
        self.energy == 0
    }

    fn unvoiced(&self) -> bool {
        self.pitch == 0
    }
}

/// Analysis window: two frames, centred on the frame.
const WINDOW: usize = FRAME * 2;
/// Frames this much quieter than the loudest are silence (dB).
const FLOOR: f32 = 45.0;
/// At most this share of the chip's output may be clipped; the loudest
/// frame's energy is lowered until it is.
const CLIPPED: f32 = 0.005;

/// Speech, at `rate`, as the chip's frames. `shift` raises the pitch by
/// semitones.
pub fn encode(samples: &[f32], rate: u32, chip: &Chip, shift: f32) -> Vec<Frame> {
    let analysed = analyse(samples, rate, chip, shift);
    // As loud as the chip can go without clipping too much: how loud the
    // filter rings depends on the frame, so the chip is asked.
    let mut loudest = 14;
    loop {
        let frames = quantise(&analysed, chip, loudest);
        let sound = decode(&frames, chip);
        let clipped = sound.iter().filter(|s| s.abs() >= 0.99).count();
        let speaking = sound.iter().filter(|s| s.abs() > 0.01).count().max(1);
        if loudest <= 6 || (clipped as f32) <= CLIPPED * speaking as f32 {
            return frames;
        }
        loudest -= 1;
    }
}

struct Analysed {
    k: [f32; 10],
    /// What drives the filter, as loud as the chip's excitation would have
    /// to be (before the energy is scaled).
    drive: f32,
    level: f32,
    period: Option<f32>,
}

fn analyse(samples: &[f32], rate: u32, chip: &Chip, shift: f32) -> Vec<Analysed> {
    let speech = to_chip_rate(samples, rate);
    let frames = speech.len().div_ceil(FRAME);
    let pitches = pitch::track(&speech, RATE, FRAME);
    // Pre-emphasis: the chip's chirp supplies the voice's slope, so the
    // filter only needs the formants.
    let mut emphasised = Vec::with_capacity(speech.len());
    let mut last = 0.0;
    for &s in &speech {
        emphasised.push(s - 0.9375 * last);
        last = s;
    }
    let analyser = Analyser::new(chip);
    let mut analysed = Vec::with_capacity(frames);
    let mut window = [0.0f32; WINDOW];
    for frame in 0..frames {
        let centre = frame * FRAME + FRAME / 2;
        for (n, slot) in window.iter_mut().enumerate() {
            let at = (centre + n).checked_sub(WINDOW / 2);
            *slot = at.and_then(|i| emphasised.get(i)).copied().unwrap_or(0.0);
        }
        let hz = pitches.get(frame).copied().unwrap_or(0.0);
        analysed.push(analyser.analyse(&window, hz, shift));
    }
    analysed
}

/// What frames are worked out from.
struct Analyser {
    hamming: [f32; WINDOW],
    window_power: f32,
    /// How loud a pulse train of the chirp is, times its period.
    chirp_power: f32,
}

impl Analyser {
    fn new(chip: &Chip) -> Self {
        let hamming: [f32; WINDOW] = std::array::from_fn(|n| {
            0.54 - 0.46 * (std::f32::consts::TAU * n as f32 / (WINDOW - 1) as f32).cos()
        });
        let window_power = hamming.iter().map(|w| w * w).sum::<f32>() / WINDOW as f32;
        Self {
            hamming,
            window_power,
            chirp_power: chip.chirp.iter().map(|&c| f32::from(c as i8).powi(2)).sum(),
        }
    }

    /// A frame from two frames of pre-emphasised speech around it, with the
    /// pitch heard there (Hz, 0 for none).
    fn analyse(&self, window: &[f32; WINDOW], hz: f32, shift: f32) -> Analysed {
        let windowed: [f32; WINDOW] = std::array::from_fn(|n| window[n] * self.hamming[n]);
        let mut r = [0.0f32; 11];
        for (lag, value) in r.iter_mut().enumerate() {
            *value = windowed[lag..]
                .iter()
                .zip(&windowed)
                .map(|(a, b)| a * b)
                .sum();
        }
        let level = (r[0] / WINDOW as f32 / self.window_power).sqrt();
        let (k, error) = reflection(&r);
        let residual = (error.max(0.0) / WINDOW as f32 / self.window_power).sqrt();
        let period = (hz > 0.0).then(|| RATE as f32 / (hz * (shift / 12.0).exp2()));
        // A pulse train of the chirp, at this period, is this loud.
        let excitation = match period {
            Some(period) => (self.chirp_power / period.max(1.0)).sqrt(),
            None => 64.0,
        };
        Analysed {
            k,
            drive: residual / excitation,
            level,
            period,
        }
    }
}

/// Analysed frames rounded to the chip's tables, with the strongest given
/// the energy at `loudest`.
fn quantise(analysed: &[Analysed], chip: &Chip, loudest: usize) -> Vec<Frame> {
    let loudest_level = analysed.iter().map(|a| a.level).fold(0.0f32, f32::max);
    let quietest = loudest_level * 10f32.powf(-FLOOR / 20.0);
    let strongest = analysed
        .iter()
        .filter(|a| a.level > quietest)
        .map(|a| a.drive)
        .fold(0.0f32, f32::max);
    let scale = if strongest > 0.0 {
        chip.energy[loudest] as f32 / strongest
    } else {
        0.0
    };
    analysed
        .iter()
        .map(|a| {
            if a.level <= quietest || a.level <= 1e-5 {
                return Frame::default();
            }
            frame_of(a, chip, scale)
        })
        .collect()
}

/// An analysed frame rounded to the chip's tables, with its energy times
/// `scale`.
fn frame_of(a: &Analysed, chip: &Chip, scale: f32) -> Frame {
    let energy = nearest_log(&chip.energy[1..15], a.drive * scale) + 1;
    let pitch = a.period.map_or(0, |period| {
        // The table's first entry is “unvoiced”.
        nearest(&chip.pitch[1..], period) + 1
    });
    let mut k = [0; 10];
    for (i, slot) in k.iter_mut().enumerate() {
        *slot = nearest(chip.k[i], a.k[i] * 512.0);
    }
    Frame { energy, pitch, k }
}

/// Reflection coefficients from autocorrelation (Levinson–Durbin), in the
/// chip's sign, and the error left over.
fn reflection(r: &[f32; 11]) -> ([f32; 10], f32) {
    let mut k = [0.0f32; 10];
    if r[0] <= 0.0 {
        return (k, 0.0);
    }
    let mut a = [0.0f32; 11];
    a[0] = 1.0;
    let mut error = r[0];
    for i in 1..=10 {
        let mut sum = r[i];
        for j in 1..i {
            sum += a[j] * r[i - j];
        }
        let ki = (-sum / error).clamp(-0.995, 0.995);
        let previous = a;
        for j in 1..i {
            a[j] = previous[j] + ki * previous[i - j];
        }
        a[i] = ki;
        error *= 1.0 - ki * ki;
        k[i - 1] = ki;
    }
    (k, error)
}

/// The index of the entry closest to `value`.
fn nearest(table: &[i32], value: f32) -> usize {
    table
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            (**a as f32 - value)
                .abs()
                .total_cmp(&(**b as f32 - value).abs())
        })
        .map_or(0, |(i, _)| i)
}

/// The same, judged by ratio, for loudness.
fn nearest_log(table: &[i32], value: f32) -> usize {
    let value = value.max(0.01).ln();
    let distance = |entry: i32| ((entry.max(1) as f32).ln() - value).abs();
    table
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| distance(**a).total_cmp(&distance(**b)))
        .map_or(0, |(i, _)| i)
}

/// Plays frames through the chip, at [`RATE`], from -1 to 1.
pub fn decode(frames: &[Frame], chip: &Chip) -> Vec<f32> {
    let mut decoder = Decoder::new(chip);
    let mut out = Vec::with_capacity((frames.len() + 1) * FRAME);
    // A silent frame at the end lets the last one fade out.
    for new in frames.iter().copied().chain([Frame::default()]) {
        decoder.frame(new, &mut out);
    }
    out
}

/// The chip, playing one frame after another.
pub struct Decoder<'a> {
    chip: &'a Chip,
    energy: i32,
    previous_energy: i32,
    pitch: i32,
    k: [i32; 10],
    x: [i32; 10],
    pitch_count: i32,
    rng: u16,
    old: Frame,
}

impl<'a> Decoder<'a> {
    pub fn new(chip: &'a Chip) -> Self {
        Self {
            chip,
            energy: 0,
            previous_energy: 0,
            pitch: 0,
            k: [0; 10],
            x: [0; 10],
            pitch_count: 0,
            rng: 0x1FFF,
            old: Frame::default(),
        }
    }

    /// Plays a frame: [`FRAME`] samples, moving from the last frame to it.
    pub fn frame(&mut self, new: Frame, out: &mut Vec<f32>) {
        let chip = self.chip;
        let old = self.old;
        let inhibit = old.unvoiced() != new.unvoiced() && !(old.silent() || new.silent())
            || old.silent() && !new.silent()
            || !old.silent() && old.unvoiced() && new.silent();
        let target_energy = if new.silent() {
            0
        } else {
            chip.energy[new.energy]
        };
        let target_pitch = if new.silent() {
            0
        } else {
            chip.pitch[new.pitch]
        };
        let target_k: [i32; 10] = std::array::from_fn(|i| {
            if new.silent() || new.unvoiced() && i >= 4 {
                0
            } else {
                chip.k[i][new.k[i]]
            }
        });
        for (step, &shift) in INTERPOLATION.iter().enumerate() {
            let last = step + 1 == INTERPOLATION.len();
            if !inhibit || last {
                self.energy += (target_energy - self.energy) >> shift;
                self.pitch += (target_pitch - self.pitch) >> shift;
                for (current, target) in self.k.iter_mut().zip(target_k) {
                    *current += (target - *current) >> shift;
                }
            }
            // Until the last step, it still speaks as the old frame did.
            let unvoiced = if last { new.unvoiced() } else { old.unvoiced() };
            for _ in 0..STEP {
                let excitation: i32 = if unvoiced {
                    if self.rng & 1 == 1 {
                        -64
                    } else {
                        64
                    }
                } else {
                    i32::from(chip.chirp[(self.pitch_count as usize).min(51)] as i8)
                };
                let rng = self.rng;
                let bit = ((rng >> 12) ^ (rng >> 3) ^ (rng >> 2) ^ rng) & 1;
                self.rng = ((rng << 1) | bit) & 0x1FFF;

                // The lattice filter, in the chip's fixed point.
                let mut u = multiply(self.previous_energy, excitation << 6);
                let mut stage = [0i32; 10];
                for i in (0..10).rev() {
                    u -= multiply(self.k[i], self.x[i]);
                    stage[i] = u;
                }
                for i in (1..10).rev() {
                    self.x[i] = self.x[i - 1] + multiply(self.k[i - 1], stage[i - 1]);
                }
                self.x[0] = stage[0];
                self.previous_energy = self.energy;

                // The DAC: 14 bits clipped to its range, of which the top
                // ten are heard.
                let sample = stage[0].clamp(-2048, 2047) & !0xF;
                out.push(sample as f32 / 2048.0);

                self.pitch_count += 1;
                if self.pitch_count >= self.pitch {
                    self.pitch_count = 0;
                }
                self.pitch_count &= 0x1FF;
            }
        }
        self.old = new;
    }
}

/// The chip's multiplier: a 10-bit coefficient times a 14-bit value.
fn multiply(a: i32, b: i32) -> i32 {
    let a = (a + 512).rem_euclid(1024) - 512;
    let b = (b + 16384).rem_euclid(32768) - 16384;
    (a * b) >> 9
}

/// How much quieter than the loudest recent speech is silence, live (dB).
const LIVE_FLOOR: f32 = 40.0;
/// Below this level, the microphone is taken to be silent.
const LIVE_SILENCE: f32 = 0.002;
/// Speech is at least this many times louder than the room's own noise,
/// which the chip would otherwise hiss along with.
const OVER_NOISE: f32 = 2.5;
/// How fast the noise level may rise, each frame (about 2 dB a second).
const NOISE_RISE: f32 = 1.006;
/// How fast the loudest level and the strongest drive are forgotten, each
/// frame (half in about 5 s).
const LIVE_MEMORY: f32 = 0.9965;
/// The strongest frames get at most this energy; it is lowered while the
/// chip clips, and raised again while it does not.
const LIVE_LOUDEST: usize = 12;
/// Where it starts, a step below, as the first word is often the loudest.
const LIVE_START: usize = 11;
const LIVE_QUIETEST: usize = 9;
/// Frames without clipping before the energy is raised a step (5 s).
const CALM_FRAMES: u32 = 200;
/// Clipping again within this many frames (0.5 s) lowers the energy.
const CLIP_AGAIN: u32 = 20;

/// Samples from when speech goes in live until the chip has said it: the
/// analysis window, and the frame the chip moves through to it.
pub const DELAY: usize = WINDOW + FRAME;

/// The chip saying again what is said into the microphone, a frame at a
/// time, at [`RATE`]: the sound of each frame comes out two frames after
/// it went in.
pub struct LiveChip {
    chip: &'static Chip,
    shift: f32,
    analyser: Analyser,
    decoder: Decoder<'static>,
    /// Speech not yet past the analysis window, as heard and pre-emphasised.
    raw: Vec<f32>,
    emphasised: Vec<f32>,
    last: f32,
    loudest: f32,
    /// The room's noise: the quietest recent level.
    noise: f32,
    strongest: f32,
    energy_step: usize,
    calm: u32,
    /// Frames since the chip last clipped.
    since_clip: u32,
    /// Frames before the energy may be lowered again.
    hold: u32,
}

impl LiveChip {
    pub fn new(chip: &'static Chip, shift: f32) -> Self {
        Self {
            chip,
            shift,
            analyser: Analyser::new(chip),
            decoder: Decoder::new(chip),
            raw: vec![0.0; WINDOW - FRAME],
            emphasised: vec![0.0; WINDOW - FRAME],
            last: 0.0,
            loudest: 0.0,
            noise: f32::MAX,
            strongest: 0.0,
            energy_step: LIVE_START,
            calm: 0,
            since_clip: u32::MAX,
            hold: 0,
        }
    }

    pub fn chip(&self) -> &'static Chip {
        self.chip
    }

    pub fn set_shift(&mut self, shift: f32) {
        self.shift = shift;
    }

    /// Forgets what was said, as after a pause in use.
    pub fn reset(&mut self) {
        *self = Self::new(self.chip, self.shift);
    }

    /// Takes speech at [`RATE`]; returns the chip's sound for every whole
    /// frame taken.
    pub fn change(&mut self, samples: &[f32]) -> Vec<f32> {
        for &s in samples {
            self.raw.push(s);
            self.emphasised.push(s - 0.9375 * self.last);
            self.last = s;
        }
        let mut out = Vec::new();
        while self.raw.len() >= WINDOW {
            let raw: &[f32; WINDOW] = self.raw[..WINDOW].try_into().expect("a whole window");
            let window: &[f32; WINDOW] = self.emphasised[..WINDOW]
                .try_into()
                .expect("a whole window");
            let hz = pitch::track(raw, RATE, WINDOW)
                .first()
                .copied()
                .unwrap_or(0.0);
            let analysed = self.analyser.analyse(window, hz, self.shift);
            self.loudest = (self.loudest * LIVE_MEMORY).max(analysed.level);
            let quietest = self.loudest * 10f32.powf(-LIVE_FLOOR / 20.0);
            self.noise = (self.noise * NOISE_RISE).min(analysed.level);
            let gate = quietest.max(LIVE_SILENCE).max(self.noise * OVER_NOISE);
            let frame = if analysed.level <= gate {
                Frame::default()
            } else {
                self.strongest = (self.strongest * LIVE_MEMORY).max(analysed.drive);
                let scale = self.chip.energy[self.energy_step] as f32 / self.strongest.max(1e-9);
                frame_of(&analysed, self.chip, scale)
            };
            let start = out.len();
            self.decoder.frame(frame, &mut out);
            // Keep the chip from clipping, as far as it can be: a lone click
            // is better than speaking much quieter, so only clipping that
            // comes back soon lowers it, a step at a time.
            self.hold = self.hold.saturating_sub(1);
            if out[start..].iter().any(|s| s.abs() >= 0.99) {
                if self.since_clip < CLIP_AGAIN
                    && self.hold == 0
                    && self.energy_step > LIVE_QUIETEST
                {
                    self.energy_step -= 1;
                    // Not again until the lower step has been heard.
                    self.hold = CLIP_AGAIN;
                }
                self.since_clip = 0;
                self.calm = 0;
            } else {
                self.since_clip = self.since_clip.saturating_add(1);
                self.calm += 1;
                if self.calm > CALM_FRAMES && self.energy_step < LIVE_LOUDEST {
                    self.energy_step += 1;
                    self.calm = 0;
                }
            }
            self.raw.drain(..FRAME);
            self.emphasised.drain(..FRAME);
        }
        out
    }
}

/// Speech at `rate`, said again by the chip, at `rate`.
pub fn speak(samples: &[f32], rate: u32, chip: &Chip, shift: f32) -> Vec<f32> {
    let frames = encode(samples, rate, chip, shift);
    from_chip_rate(&decode(&frames, chip), rate)
}

/// Brings speech down to 8 kHz, keeping out what the chip could not hold.
fn to_chip_rate(samples: &[f32], rate: u32) -> Vec<f32> {
    if rate == RATE {
        return samples.to_vec();
    }
    resample(&low_pass(samples, rate), rate, RATE)
}

/// The chip's sound at `rate`, without the copies of it above 4 kHz that
/// straight lines between its samples would leave, as MAME plays it.
fn from_chip_rate(samples: &[f32], rate: u32) -> Vec<f32> {
    if rate == RATE {
        return samples.to_vec();
    }
    low_pass(&resample(samples, RATE, rate), rate)
}

/// A windowed-sinc low pass just under 4 kHz.
fn low_pass(samples: &[f32], rate: u32) -> Vec<f32> {
    const TAPS: usize = 63;
    let cutoff = 3_800.0 / rate as f32;
    let taps: Vec<f32> = (0..TAPS)
        .map(|n| {
            let m = n as f32 - (TAPS - 1) as f32 / 2.0;
            let sinc = if m == 0.0 {
                2.0 * cutoff
            } else {
                (std::f32::consts::TAU * cutoff * m).sin() / (std::f32::consts::PI * m)
            };
            let window = 0.54 - 0.46 * (std::f32::consts::TAU * n as f32 / (TAPS - 1) as f32).cos();
            sinc * window
        })
        .collect();
    (0..samples.len())
        .map(|i| {
            taps.iter()
                .enumerate()
                .filter_map(|(n, t)| {
                    (i + n)
                        .checked_sub(TAPS / 2)
                        .and_then(|j| samples.get(j))
                        .map(|s| s * t)
                })
                .sum()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_in_order() {
        for chip in &CHIPS {
            assert!(chip.pitch.windows(2).all(|w| w[0] < w[1]), "{}", chip.id);
            for table in chip.k {
                assert!(table.windows(2).all(|w| w[0] < w[1]), "{}", chip.id);
            }
        }
    }

    /// A buzz through two resonances, like a vowel.
    fn vowel(hz: f32, seconds: f32) -> Vec<f32> {
        let n = (RATE as f32 * seconds) as usize;
        let mut out = vec![0.0f32; n];
        let period = (RATE as f32 / hz) as usize;
        let mut source = vec![0.0f32; n];
        for i in (0..n).step_by(period) {
            source[i] = 1.0;
        }
        let mut signal = source;
        for (freq, bw) in [(700.0f32, 80.0f32), (1200.0, 90.0)] {
            let r = (-std::f32::consts::PI * bw / RATE as f32).exp();
            let theta = std::f32::consts::TAU * freq / RATE as f32;
            let (a1, a2) = (2.0 * r * theta.cos(), -r * r);
            let (mut y1, mut y2) = (0.0, 0.0);
            for s in &mut signal {
                let y = *s + a1 * y1 + a2 * y2;
                y2 = y1;
                y1 = y;
                *s = y;
            }
        }
        let peak = signal.iter().fold(0f32, |p, s| p.max(s.abs()));
        for (o, s) in out.iter_mut().zip(signal) {
            *o = s / peak * 0.5;
        }
        out
    }

    /// The strongest frequency between `from` and `to` Hz.
    fn peak(samples: &[f32], from: f32, to: f32) -> f32 {
        let (mut best, mut best_power) = (0.0, 0.0);
        let mut f = from;
        while f < to {
            let w = std::f32::consts::TAU * f / RATE as f32;
            let (mut re, mut im) = (0.0, 0.0);
            for (n, s) in samples.iter().enumerate() {
                re += s * (w * n as f32).cos();
                im += s * (w * n as f32).sin();
            }
            if re * re + im * im > best_power {
                (best, best_power) = (f, re * re + im * im);
            }
            f += 10.0;
        }
        best
    }

    #[test]
    fn a_vowel_keeps_its_pitch_and_formants() {
        let input = vowel(120.0, 1.0);
        for chip in &CHIPS {
            let frames = encode(&input, RATE, chip, 0.0);
            assert!(
                frames
                    .iter()
                    .filter(|f| !f.silent() && !f.unvoiced())
                    .count()
                    > 30
            );
            let output = decode(&frames, chip);
            let middle = &output[2_000..6_000];
            let track = pitch::track(middle, RATE, 200);
            let hz = pitch::median(&track).unwrap();
            assert!((hz / 120.0 - 1.0).abs() < 0.06, "{}: {hz} Hz", chip.id);
            let f1 = peak(middle, 500.0, 950.0);
            assert!((600.0..820.0).contains(&f1), "{}: F1 {f1}", chip.id);
            let level = (middle.iter().map(|s| s * s).sum::<f32>() / middle.len() as f32).sqrt();
            assert!(level > 0.03, "{}: {level}", chip.id);
            let clipped = middle.iter().filter(|s| s.abs() > 0.99).count();
            assert!(
                clipped < middle.len() / 50,
                "{}: {clipped} clipped",
                chip.id
            );
        }
    }

    #[test]
    fn hiss_and_silence() {
        let chip = &CHIPS[2];
        let mut noise = vec![0.0f32; RATE as usize / 2];
        let mut seed = 1u32;
        for s in &mut noise[..RATE as usize / 4] {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *s = (seed >> 9) as f32 / (1 << 22) as f32 - 1.0;
        }
        let frames = encode(&noise, RATE, chip, 0.0);
        assert!(frames[2..8].iter().all(|f| f.unvoiced() && !f.silent()));
        assert!(frames[14..].iter().all(Frame::silent));
        let output = decode(&frames, chip);
        assert!(output[3_000..].iter().all(|s| s.abs() < 0.05));
    }

    /// Live, a vowel comes out with its pitch and formant, a frame at a
    /// time, however it is handed over.
    #[test]
    fn live_frames() {
        // A quiet room first, then a vowel.
        let mut seed = 1u32;
        let mut input: Vec<f32> = (0..2_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 * 0.01 - 0.005
            })
            .collect();
        input.extend(vowel(120.0, 1.0));
        let mut live = LiveChip::new(&CHIPS[2], 0.0);
        let mut output = Vec::new();
        for piece in input.chunks(137) {
            output.extend(live.change(piece));
        }
        assert_eq!(output.len(), input.len() / FRAME * FRAME);
        // The room's noise is not spoken.
        assert!(output[..1_600].iter().all(|s| s.abs() < 0.01));
        let middle = &output[5_000..9_000];
        let hz = pitch::median(&pitch::track(middle, RATE, 200)).unwrap();
        assert!((hz / 120.0 - 1.0).abs() < 0.06, "{hz} Hz");
        let f1 = peak(middle, 500.0, 950.0);
        assert!((600.0..820.0).contains(&f1), "F1 {f1}");
        let level = (middle.iter().map(|s| s * s).sum::<f32>() / middle.len() as f32).sqrt();
        assert!(level > 0.03, "{level}");
        // Silence after it is silent.
        let mut quiet = Vec::new();
        for _ in 0..10 {
            quiet.extend(live.change(&[0.0; FRAME]));
        }
        assert!(quiet[4 * FRAME..].iter().all(|s| s.abs() < 0.01));
    }

    #[test]
    fn pitch_moves() {
        let input = vowel(110.0, 0.6);
        let chip = &CHIPS[2];
        let output = decode(&encode(&input, RATE, chip, 12.0), chip);
        let hz = pitch::median(&pitch::track(&output[1_000..4_000], RATE, 200)).unwrap();
        assert!((hz / 220.0 - 1.0).abs() < 0.06, "{hz} Hz");
    }
}
