//! Phonemes to timed elements to control frames, with the pitch contour.
//! From Whackintalk's `prosody/` and `voices/`.

use super::klatt::*;
use super::phonemes::{phone, silence_phone, Kind, Partial, Phone, SILENCE, VOICE_BAR};

pub const DEFAULT_RATE: f64 = 180.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Voice {
    pub id: &'static str,
    pub name: &'static str,
    /// Hz.
    pub base_pitch: f64,
    /// Pitch range, percent of the base.
    pub pitch_mod: f64,
    /// Words per minute.
    pub rate: f64,
    /// Vocal tract length: above 1 is a smaller speaker.
    pub formant_scale: f64,
    pub f1_scale: f64,
    pub open_quotient: f64,
    pub tilt: f64,
    /// Aspiration mixed into voiced sounds, dB.
    pub breathiness: f64,
    pub flutter: f64,
    pub duration_scale: f64,
    pub gain: f64,
    pub whisper: bool,
    /// Singing: semitones above the base, one per syllable.
    pub melody: &'static [f64],
    pub vibrato_hz: f64,
    pub vibrato_cents: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminal {
    Fall,
    Rise,
    Level,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Unit {
    Phone {
        key: &'static str,
        stress: u8,
        phrase: usize,
        emphasis: i8,
    },
    Pause(f64),
}

#[derive(Debug, Clone)]
pub struct Element {
    pub dur: f64,
    pub tran: f64,
    pub target: Frame,
    pub end: Option<Frame>,
    pub voiced: bool,
    pub stress: u8,
    pub nucleus: bool,
    pub phrase: usize,
    pub emphasis: i8,
}

const LEAD_SILENCE_MS: f64 = 40.0;
const TAIL_SILENCE_MS: f64 = 90.0;
const CODA_TRANSITION_MS: f64 = 32.0;
const BURST_MS: f64 = 8.0;

fn quiet(dur: f64, tran: f64, target: Frame) -> Element {
    Element {
        dur,
        tran,
        target,
        end: None,
        voiced: false,
        stress: 0,
        nucleus: false,
        phrase: 0,
        emphasis: 0,
    }
}

pub fn build_elements(units: &[Unit], voice: &Voice, rate: f64) -> Vec<Element> {
    let rate_scale = DEFAULT_RATE / rate.max(40.0) * voice.duration_scale;
    let silence = resolve(&[&[(AV, 0.0), (AF, 0.0), (AH, 0.0)]], voice);
    let mut out = vec![quiet(LEAD_SILENCE_MS, 0.0, silence)];
    for (i, unit) in units.iter().enumerate() {
        match unit {
            Unit::Pause(ms) => out.push(quiet(*ms, 20.0, silence)),
            Unit::Phone { key, .. } => {
                let spec = phone(key).unwrap_or_else(silence_phone);
                let prev = previous_phone(units, i);
                let next = next_phone(units, i);
                let last = phrase_final(units, i);
                emit(&mut out, unit, spec, prev, next, last, rate_scale, voice);
            }
        }
    }
    out.push(quiet(TAIL_SILENCE_MS, 25.0, silence));
    out
}

#[allow(clippy::too_many_arguments)]
fn emit(
    out: &mut Vec<Element>,
    unit: &Unit,
    spec: &Phone,
    prev: Option<&Phone>,
    next: Option<&Phone>,
    phrase_final: bool,
    rate_scale: f64,
    voice: &Voice,
) {
    let Unit::Phone {
        stress,
        phrase,
        emphasis,
        ..
    } = *unit
    else {
        return;
    };
    let element =
        |dur: f64, tran: f64, target: Frame, end: Option<Frame>, voiced: bool, nucleus: bool| {
            Element {
                dur,
                tran: tran.min(dur),
                target,
                end,
                voiced,
                stress,
                nucleus,
                phrase,
                emphasis,
            }
        };
    let obstruent = matches!(spec.kind, Kind::Stop | Kind::Affricate | Kind::Fricative);
    if obstruent && prev.is_some_and(Phone::sonorant) {
        if let Some(last) = out.last() {
            let locus = resolve(&[spec.target], voice);
            let mut t = last.end.unwrap_or(last.target);
            for k in [F1, F2, F3, B1, B2, B3] {
                t[k] = locus[k];
            }
            let d = CODA_TRANSITION_MS * rate_scale.clamp(0.6, 1.4);
            out.push(Element {
                dur: d,
                tran: d,
                target: t,
                end: None,
                voiced: true,
                stress: 0,
                nucleus: false,
                phrase,
                emphasis,
            });
        }
    }

    let base = duration(spec, stress, emphasis, phrase_final, rate_scale);
    match spec.kind {
        Kind::Stop => {
            let locus = resolve(&[spec.target], voice);
            let closure = compress(spec.closure.unwrap_or(60.0), 0.55, rate_scale);
            let bar = if spec.voiced { VOICE_BAR } else { SILENCE };
            out.push(element(
                closure,
                12.0,
                resolve(&[spec.target, bar], voice),
                None,
                spec.voiced,
                false,
            ));
            let burst = resolve(&[spec.target, spec.burst.unwrap_or(&[])], voice);
            out.push(element(BURST_MS, 2.0, burst, None, false, false));
            let vot = compress(spec.vot.unwrap_or(20.0), 0.5, rate_scale);
            if vot > 1.0 {
                let mut asp = match next {
                    Some(next) => resolve(&[next.target], voice),
                    None => locus,
                };
                asp[AV] = 0.0;
                asp[AF] = 0.0;
                asp[AH] = if spec.voiced { 40.0 } else { 52.0 };
                for k in [A2, A3, A4, A5, A6, AB] {
                    asp[k] = 0.0;
                }
                out.push(element(vot, vot, asp, None, false, false));
            }
        }
        Kind::Affricate => {
            let closure = compress(spec.closure.unwrap_or(55.0), 0.55, rate_scale);
            let bar = if spec.voiced { VOICE_BAR } else { SILENCE };
            out.push(element(
                closure,
                12.0,
                resolve(&[spec.target, bar], voice),
                None,
                spec.voiced,
                false,
            ));
            let burst = resolve(&[spec.target, spec.burst.unwrap_or(&[])], voice);
            out.push(element(BURST_MS, 2.0, burst, None, false, false));
            out.push(element(
                base,
                6.0,
                resolve(&[spec.target], voice),
                None,
                spec.voiced,
                false,
            ));
        }
        Kind::Aspirate => {
            // /h/ takes the shape of what follows.
            let shape = match next {
                Some(next) => resolve(&[next.target], voice),
                None => resolve(&[], voice),
            };
            let mut t = resolve(&[spec.target], voice);
            for k in [F1, F2, F3, F4, F5, B1, B2, B3] {
                t[k] = shape[k];
            }
            out.push(element(base, spec.tran * rate_scale, t, None, false, false));
        }
        _ => {
            let target = resolve(&[spec.target], voice);
            let end = spec.end.map(|end| resolve(&[end], voice));
            out.push(element(
                base,
                spec.tran * rate_scale.clamp(0.6, 1.5),
                target,
                end,
                spec.voiced,
                spec.nucleus(),
            ));
        }
    }
}

fn duration(spec: &Phone, stress: u8, emphasis: i8, phrase_final: bool, rate_scale: f64) -> f64 {
    let mut d = spec.dur;
    if spec.nucleus() {
        d *= match stress {
            1 => 1.25,
            2 => 1.08,
            _ => 0.85,
        };
        if emphasis > 0 {
            d *= 1.2;
        } else if emphasis < 0 {
            d *= 0.88;
        }
    }
    if phrase_final {
        d *= 1.3;
    }
    compress(d, if spec.nucleus() { 0.3 } else { 0.55 }, rate_scale)
}

/// Scales by `rate_scale`, but never below `floor` of the duration.
fn compress(d: f64, floor: f64, rate_scale: f64) -> f64 {
    let min = d * floor;
    min + (d - min) * rate_scale.clamp(0.35, 3.0)
}

/// The neutral frame with `partials` laid over it in order, then the voice.
fn resolve(partials: &[Partial], voice: &Voice) -> Frame {
    let mut f = Frame::default();
    let mut oq = None;
    let mut tilt = None;
    for partial in partials {
        for &(k, v) in *partial {
            f[k] = v;
            match k {
                OQ => oq = Some(v),
                TILT => tilt = Some(v),
                _ => {}
            }
        }
    }
    let s = voice.formant_scale;
    f[F1] *= s * voice.f1_scale;
    for k in [F2, F3, F4, F5, FNP, FNZ, B1, B2, B3] {
        f[k] *= s;
    }
    f[OQ] = oq.unwrap_or(voice.open_quotient);
    f[TILT] = tilt.unwrap_or(voice.tilt);
    if f[AV] > 0.0 && voice.breathiness > 0.0 {
        f[AH] = f[AH].max(voice.breathiness);
    }
    if voice.whisper && f[AV] > 0.0 {
        f[AH] = f[AH].max(f[AV] - 4.0);
        f[AV] = 0.0;
    }
    f
}

fn previous_phone(units: &[Unit], i: usize) -> Option<&'static Phone> {
    match units[..i].last()? {
        Unit::Pause(_) => None,
        Unit::Phone { key, .. } => phone(key),
    }
}

fn next_phone(units: &[Unit], i: usize) -> Option<&'static Phone> {
    match units.get(i + 1)? {
        Unit::Pause(_) => None,
        Unit::Phone { key, .. } => phone(key),
    }
}

fn phrase_final(units: &[Unit], i: usize) -> bool {
    for unit in &units[i + 1..] {
        match unit {
            Unit::Pause(_) => return true,
            Unit::Phone { key, .. } => {
                if phone(key).is_some_and(Phone::nucleus) {
                    return false;
                }
            }
        }
    }
    true
}

/// JavaScript's `Math.round`.
fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

const AMP_TRANSITION_MS: f64 = 8.0;

pub fn render_frames(
    elements: &[Element],
    voice: &Voice,
    terminals: &[(usize, Terminal)],
) -> Vec<Frame> {
    let f0 = contour(elements, voice, terminals);
    let mut frames: Vec<Frame> = Vec::new();
    let mut carry = elements.first().map(|e| {
        let mut f = e.target;
        f[AV] = 0.0;
        f[AF] = 0.0;
        f[AH] = 0.0;
        f
    });
    let mut debt = 0.0;
    for e in elements {
        let exact = e.dur / FRAME_MS + debt;
        let n = round(exact).max(if e.dur > 0.0 { 1.0 } else { 0.0 });
        debt = exact - n;
        let from = carry.unwrap_or(e.target);
        let tran_frames = (e.tran / FRAME_MS).max(0.0);
        let amp_frames = (e.tran.min(AMP_TRANSITION_MS) / FRAME_MS).max(0.0);
        for k in 0..n as usize {
            let pos = k as f64 + 0.5;
            let mut f = if pos < tran_frames {
                let ts = pos / tran_frames;
                let ta = if amp_frames > 0.0 {
                    (pos / amp_frames).min(1.0)
                } else {
                    1.0
                };
                blend(&from, &e.target, ts, ta)
            } else if let Some(end) = &e.end {
                let span = (n - tran_frames).max(1e-6);
                let t = ((pos - tran_frames) / span).clamp(0.0, 1.0);
                blend(&e.target, end, t, t)
            } else {
                e.target
            };
            let at = (f0.len() - 1).min(frames.len());
            f[F0] = if e.voiced { f64::from(f0[at]) } else { 0.0 };
            frames.push(f);
        }
        carry = Some(e.end.unwrap_or(e.target));
    }
    frames
}

const DECLINATION: f64 = 0.2;
const TERMINAL_ZONE: f64 = 0.28;

struct Span {
    start: f64,
    end: f64,
}

/// The pitch at each frame (as Whackintalk keeps it, in single precision).
fn contour(elements: &[Element], voice: &Voice, terminals: &[(usize, Terminal)]) -> Vec<f32> {
    struct Anchor {
        center: f64,
        width: f64,
        stress: u8,
        phrase: usize,
        emphasis: i8,
    }
    let mut anchors = Vec::new();
    // In the order they were first seen.
    let mut phrases: Vec<(usize, Span)> = Vec::new();
    let mut nuclei = Vec::new();
    let mut t = 0.0;
    for e in elements {
        if e.nucleus {
            nuclei.push(Span {
                start: t,
                end: t + e.dur,
            });
        }
        if e.nucleus && (e.stress > 0 || e.emphasis > 0) {
            anchors.push(Anchor {
                center: t + e.dur * 0.55,
                width: (e.dur * 1.1).max(70.0),
                stress: if e.stress > 0 { e.stress } else { 1 },
                phrase: e.phrase,
                emphasis: e.emphasis,
            });
        }
        if e.voiced || e.nucleus {
            match phrases.iter_mut().find(|(id, _)| *id == e.phrase) {
                Some((_, p)) => p.end = t + e.dur,
                None => phrases.push((
                    e.phrase,
                    Span {
                        start: t,
                        end: t + e.dur,
                    },
                )),
            }
        }
        t += e.dur;
    }
    let count = round(t / FRAME_MS).max(1.0) as usize;
    let base = voice.base_pitch;
    let mut out = vec![0f32; count];

    if !voice.melody.is_empty() {
        let notes: Vec<(Span, f64)> = nuclei
            .into_iter()
            .enumerate()
            .map(|(i, n)| {
                (
                    n,
                    base * 2f64.powf(voice.melody[i % voice.melody.len()] / 12.0),
                )
            })
            .collect();
        for (i, slot) in out.iter_mut().enumerate() {
            let time = i as f64 * FRAME_MS;
            *slot = if notes.is_empty() {
                base as f32
            } else {
                nearest(notes.iter().map(|(s, hz)| (s, *hz)), time).unwrap_or(base) as f32
            };
        }
        vibrato(&mut out, voice);
        return out;
    }

    let accent_scale = voice.pitch_mod / 100.0 * base;
    for (i, slot) in out.iter_mut().enumerate() {
        let time = i as f64 * FRAME_MS;
        let phrase_id = nearest(phrases.iter().map(|(id, s)| (s, *id)), time).unwrap_or(0);
        let mut f = base;
        if let Some((_, p)) = phrases.iter().find(|(id, _)| *id == phrase_id) {
            if p.end > p.start {
                let rel = ((time - p.start) / (p.end - p.start)).clamp(0.0, 1.0);
                f = base * (1.0 + DECLINATION * (0.5 - rel));
                let terminal = terminals
                    .iter()
                    .find(|(id, _)| *id == phrase_id)
                    .map_or(Terminal::Fall, |(_, t)| *t);
                if rel > 1.0 - TERMINAL_ZONE {
                    let k = (rel - (1.0 - TERMINAL_ZONE)) / TERMINAL_ZONE;
                    let target = match terminal {
                        Terminal::Fall => 0.72,
                        Terminal::Rise => 1.45,
                        Terminal::Level => 1.0,
                    };
                    f *= 1.0 + (target - 1.0) * smoothstep(k);
                }
            }
        }
        let mut accent = 0.0;
        for a in anchors.iter().filter(|a| a.phrase == phrase_id) {
            let x = (time - a.center) / a.width;
            if x <= -1.0 || x >= 1.0 {
                continue;
            }
            let shape = 0.5 + 0.5 * (std::f64::consts::PI * x).cos();
            let emph = if a.emphasis > 0 {
                1.5
            } else if a.emphasis < 0 {
                0.4
            } else {
                1.0
            };
            accent += accent_scale * (if a.stress == 1 { 0.55 } else { 0.26 }) * shape * emph;
        }
        *slot = (base * 0.5).max(f + accent) as f32;
    }
    vibrato(&mut out, voice);
    out
}

/// The value of the span containing `time`, or else of the nearest one
/// (the first of equals).
fn nearest<'a, T: Copy>(spans: impl Iterator<Item = (&'a Span, T)>, time: f64) -> Option<T> {
    let mut best = None;
    let mut best_distance = f64::INFINITY;
    for (span, value) in spans {
        if time >= span.start && time <= span.end {
            return Some(value);
        }
        let d = if time < span.start {
            span.start - time
        } else {
            time - span.end
        };
        if d < best_distance {
            best_distance = d;
            best = Some(value);
        }
    }
    best
}

fn vibrato(f0: &mut [f32], voice: &Voice) {
    if voice.vibrato_hz <= 0.0 || voice.vibrato_cents <= 0.0 {
        return;
    }
    for (i, f) in f0.iter_mut().enumerate() {
        let t = i as f64 * FRAME_MS / 1000.0;
        let wobble = voice.vibrato_cents / 1200.0
            * (2.0 * std::f64::consts::PI * voice.vibrato_hz * t).sin();
        *f = (f64::from(*f) * 2f64.powf(wobble)) as f32;
    }
}

fn smoothstep(x: f64) -> f64 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub static VOICES: &[Voice] = &[
    Voice {
        id: "fred",
        name: "Fred",
        base_pitch: 92.0,
        pitch_mod: 47.0,
        rate: 180.0,
        formant_scale: 0.98,
        f1_scale: 1.0,
        open_quotient: 0.46,
        tilt: 3200.0,
        breathiness: 0.0,
        flutter: 0.22,
        duration_scale: 1.0,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "ralph",
        name: "Ralph",
        base_pitch: 62.0,
        pitch_mod: 38.0,
        rate: 165.0,
        formant_scale: 0.91,
        f1_scale: 0.97,
        open_quotient: 0.4,
        tilt: 2300.0,
        breathiness: 10.0,
        flutter: 0.35,
        duration_scale: 1.05,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "junior",
        name: "Junior",
        base_pitch: 160.0,
        pitch_mod: 58.0,
        rate: 175.0,
        formant_scale: 1.22,
        f1_scale: 1.04,
        open_quotient: 0.5,
        tilt: 3900.0,
        breathiness: 6.0,
        flutter: 0.3,
        duration_scale: 0.95,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "kathy",
        name: "Kathy",
        base_pitch: 185.0,
        pitch_mod: 50.0,
        rate: 180.0,
        formant_scale: 1.15,
        f1_scale: 1.02,
        open_quotient: 0.58,
        tilt: 3500.0,
        breathiness: 20.0,
        flutter: 0.22,
        duration_scale: 1.0,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "princess",
        name: "Princess",
        base_pitch: 255.0,
        pitch_mod: 62.0,
        rate: 185.0,
        formant_scale: 1.3,
        f1_scale: 1.05,
        open_quotient: 0.6,
        tilt: 4200.0,
        breathiness: 22.0,
        flutter: 0.28,
        duration_scale: 0.95,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "albert",
        name: "Albert",
        base_pitch: 70.0,
        pitch_mod: 24.0,
        rate: 145.0,
        formant_scale: 1.06,
        f1_scale: 1.0,
        open_quotient: 0.34,
        tilt: 1700.0,
        breathiness: 32.0,
        flutter: 0.65,
        duration_scale: 1.1,
        gain: 0.95,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "zarvox",
        name: "Zarvox",
        base_pitch: 100.0,
        pitch_mod: 0.0,
        rate: 170.0,
        formant_scale: 1.0,
        f1_scale: 1.0,
        open_quotient: 0.28,
        tilt: 6500.0,
        breathiness: 0.0,
        flutter: 0.0,
        duration_scale: 1.0,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "trinoids",
        name: "Trinoids",
        base_pitch: 130.0,
        pitch_mod: 75.0,
        rate: 165.0,
        formant_scale: 1.45,
        f1_scale: 1.1,
        open_quotient: 0.33,
        tilt: 6800.0,
        breathiness: 0.0,
        flutter: 0.5,
        duration_scale: 1.05,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "whisper",
        name: "Whisper",
        base_pitch: 100.0,
        pitch_mod: 0.0,
        rate: 170.0,
        formant_scale: 1.0,
        f1_scale: 1.0,
        open_quotient: 0.7,
        tilt: 5000.0,
        breathiness: 0.0,
        flutter: 0.0,
        duration_scale: 1.05,
        gain: 1.0,
        whisper: true,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "bahh",
        name: "Bahh",
        base_pitch: 88.0,
        pitch_mod: 8.0,
        rate: 120.0,
        formant_scale: 1.0,
        f1_scale: 1.0,
        open_quotient: 0.42,
        tilt: 2600.0,
        breathiness: 8.0,
        flutter: 1.0,
        duration_scale: 1.3,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "deranged",
        name: "Deranged",
        base_pitch: 115.0,
        pitch_mod: 145.0,
        rate: 200.0,
        formant_scale: 1.05,
        f1_scale: 1.0,
        open_quotient: 0.44,
        tilt: 4200.0,
        breathiness: 10.0,
        flutter: 0.9,
        duration_scale: 0.9,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "bubbles",
        name: "Bubbles",
        base_pitch: 135.0,
        pitch_mod: 42.0,
        rate: 160.0,
        formant_scale: 0.86,
        f1_scale: 1.0,
        open_quotient: 0.66,
        tilt: 850.0,
        breathiness: 14.0,
        flutter: 0.7,
        duration_scale: 1.1,
        gain: 1.05,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "hysterical",
        name: "Hysterical",
        base_pitch: 200.0,
        pitch_mod: 125.0,
        rate: 225.0,
        formant_scale: 1.28,
        f1_scale: 1.05,
        open_quotient: 0.5,
        tilt: 4600.0,
        breathiness: 12.0,
        flutter: 0.55,
        duration_scale: 0.85,
        gain: 1.0,
        whisper: false,
        melody: &[],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "bells",
        name: "Bells",
        base_pitch: 190.0,
        pitch_mod: 0.0,
        rate: 125.0,
        formant_scale: 1.1,
        f1_scale: 1.0,
        open_quotient: 0.34,
        tilt: 7000.0,
        breathiness: 0.0,
        flutter: 0.05,
        duration_scale: 1.25,
        gain: 1.0,
        whisper: false,
        melody: &[0.0, 4.0, 7.0, 12.0, 7.0, 4.0],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
    Voice {
        id: "cellos",
        name: "Cellos",
        base_pitch: 92.0,
        pitch_mod: 0.0,
        rate: 115.0,
        formant_scale: 0.95,
        f1_scale: 1.0,
        open_quotient: 0.4,
        tilt: 2100.0,
        breathiness: 6.0,
        flutter: 0.1,
        duration_scale: 1.3,
        gain: 1.0,
        whisper: false,
        melody: &[
            0.0, 2.0, 3.0, 5.0, 7.0, 3.0, 7.0, 5.0, 1.0, 2.0, 3.0, 5.0, 3.0, 2.0, 3.0,
        ],
        vibrato_hz: 5.2,
        vibrato_cents: 35.0,
    },
    Voice {
        id: "goodnews",
        name: "Good News",
        base_pitch: 150.0,
        pitch_mod: 0.0,
        rate: 135.0,
        formant_scale: 1.06,
        f1_scale: 1.0,
        open_quotient: 0.42,
        tilt: 4400.0,
        breathiness: 4.0,
        flutter: 0.12,
        duration_scale: 1.2,
        gain: 1.0,
        whisper: false,
        melody: &[0.0, 0.0, 4.0, 7.0, 12.0, 7.0, 9.0, 7.0, 4.0, 5.0, 4.0, 0.0],
        vibrato_hz: 5.5,
        vibrato_cents: 22.0,
    },
    Voice {
        id: "badnews",
        name: "Bad News",
        base_pitch: 78.0,
        pitch_mod: 0.0,
        rate: 100.0,
        formant_scale: 0.93,
        f1_scale: 1.0,
        open_quotient: 0.38,
        tilt: 1900.0,
        breathiness: 10.0,
        flutter: 0.15,
        duration_scale: 1.45,
        gain: 1.0,
        whisper: false,
        melody: &[0.0, 0.0, 0.0, 0.0, 3.0, 2.0, 0.0, 3.0, 2.0, 0.0, -2.0, 0.0],
        vibrato_hz: 4.6,
        vibrato_cents: 28.0,
    },
    Voice {
        id: "pipeorgan",
        name: "Pipe Organ",
        base_pitch: 68.0,
        pitch_mod: 0.0,
        rate: 110.0,
        formant_scale: 0.9,
        f1_scale: 1.0,
        open_quotient: 0.36,
        tilt: 2700.0,
        breathiness: 0.0,
        flutter: 0.04,
        duration_scale: 1.4,
        gain: 1.0,
        whisper: false,
        melody: &[0.0, 0.0, -2.0, -4.0, -5.0, -4.0, -2.0, 0.0, 3.0, 0.0],
        vibrato_hz: 0.0,
        vibrato_cents: 0.0,
    },
];
