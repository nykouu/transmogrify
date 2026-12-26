//! Turns notes into sound: each note's recording is stretched to its length,
//! moved to its pitch one vocal-cord pulse at a time (PSOLA), and blended
//! with the one before, as `oto.ini` says.

use anyhow::Result;

use super::bank::{midi, Bank, Entry, RATE};
use super::pitch;

/// Samples between frames of the pitch analysis (5 ms).
const FRAME: usize = RATE as usize / 200;
/// Recordings are analysed at a quarter of the rate, which is plenty.
const SHRINK: usize = 4;
/// A note this soon after the last one is joined to it.
const JOINED: f32 = 0.05;
/// Fade at the start and end of a phrase or word on its own (s).
const EDGE: f32 = 0.02;
/// The end of a word lasts at most this long after its note starts (s).
const TAIL: f32 = 0.3;

/// What a note does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A syllable or sound, from `start`.
    Sound,
    /// A consonant recorded after a vowel (“a k”): sits right before the
    /// next note, however long that note's consonant is.
    Lead,
    /// The end of a word or phrase (“a R”, “aa -”), at its own length.
    Tail,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// Aliases to try, best first.
    pub aliases: Vec<String>,
    /// Seconds.
    pub start: f32,
    pub end: f32,
    pub kind: Kind,
}

/// A note with its recording found.
struct Placed {
    entry: Entry,
    /// When its note starts, and where the sound begins and ends (s).
    start: f32,
    begin: f32,
    end: f32,
    /// Blended in from the one before, and out into the next.
    fade_in: f32,
    fade_out: f32,
}

fn ms(value: f32) -> f32 {
    value / 1000.0
}

/// `entry`, with what comes before its note cut so that, less the blend,
/// it takes at most half of the `room` (s) since the note before started.
/// The recording is cut rather than moved, so its consonant still falls
/// where the note starts.
fn fit(entry: &Entry, room: f32) -> Entry {
    let mut entry = entry.clone();
    let reach = entry.preutterance - entry.overlap.max(0.0);
    let most = (room * 1000.0 / 2.0).max(0.0);
    if reach <= most || reach <= 0.0 {
        return entry;
    }
    let scale = most / reach;
    let preutterance = entry.preutterance * scale;
    let cut = entry.preutterance - preutterance;
    entry.offset += cut;
    entry.consonant = (entry.consonant - cut).max(0.0);
    if entry.cutoff < 0.0 {
        entry.cutoff = (entry.cutoff + cut).min(-1.0);
    }
    entry.preutterance = preutterance;
    entry.overlap = entry.overlap.max(0.0) * scale;
    entry
}

/// Where the sound of an entry is in its recording, in samples.
fn span(entry: &Entry, length: usize) -> (usize, usize) {
    let at = |ms: f32| (ms.max(0.0) * RATE as f32 / 1000.0) as usize;
    let start = at(entry.offset).min(length);
    let end = if entry.cutoff < 0.0 {
        start + at(-entry.cutoff)
    } else {
        length.saturating_sub(at(entry.cutoff))
    };
    (start, end.clamp(start, length))
}

/// Renders notes with a pitch for every moment. Returns samples at
/// [`RATE`], starting at the first sound, and how many seconds before the
/// first note's start that sound begins.
pub fn render(
    bank: &Bank,
    notes: &[Note],
    pitch_at: &dyn Fn(f32) -> f32,
) -> Result<(Vec<f32>, f32)> {
    let mut placed: Vec<Placed> = Vec::new();
    for (i, note) in notes.iter().enumerate() {
        let middle = (note.start + note.end) / 2.0;
        let key = midi(pitch_at(middle));
        let Some(entry) = note.aliases.iter().find_map(|alias| bank.find(alias, key)) else {
            log::debug!("the voicebank has none of {:?}", note.aliases);
            continue;
        };
        let mut start = note.start;
        if note.kind == Kind::Lead {
            // Just before the next note's consonant.
            let Some(next) = notes.get(i + 1) else {
                continue;
            };
            let next_key = midi(pitch_at((next.start + next.end) / 2.0));
            let lead = next
                .aliases
                .iter()
                .find_map(|alias| bank.find(alias, next_key))
                .map_or(0.06, |e| ms(e.preutterance));
            start = next.start - lead;
            let earliest = placed.last().map_or(f32::MIN, |p| p.start + 0.04);
            if start < earliest {
                continue;
            }
        }
        // Like UTAU, a sound that would reach back over more than half of
        // the note before is fitted in: a CVVC “a s” often carries half a
        // second of vowel, far more than a spoken syllable lasts.
        let entry = match placed.last() {
            Some(before) => fit(entry, start - before.start),
            None => entry.clone(),
        };
        placed.push(Placed {
            begin: start - ms(entry.preutterance),
            entry,
            start,
            end: note.end,
            fade_in: EDGE,
            fade_out: EDGE,
        });
        // A sound that ends a word keeps its own length.
        if note.kind == Kind::Tail {
            if let Some(p) = placed.last_mut() {
                p.end = f32::NAN;
            }
        }
    }
    let Some(first) = placed.first() else {
        return Ok((Vec::new(), 0.0));
    };
    let origin = first.begin;
    let lead_in = first.start - first.begin;
    // Each sound lasts until the next one has blended in.
    for i in 0..placed.len() {
        let next = placed
            .get(i + 1)
            .map(|n| (n.begin, n.start, ms(n.entry.overlap).max(0.0)));
        let here = &placed[i];
        let natural = {
            let length = bank.recording(&here.entry.file)?.len();
            let (start, end) = span(&here.entry, length);
            (end - start) as f32 / RATE as f32
        };
        let mut end = if here.end.is_nan() {
            here.start + (natural - (here.start - here.begin)).clamp(0.05, TAIL)
        } else {
            here.end + EDGE
        };
        let mut fade_out = EDGE;
        if let Some((begin, start, overlap)) = next {
            if begin <= end + JOINED || here.end.is_nan() && begin < here.begin + natural {
                end = begin + overlap.max(0.005);
                fade_out = overlap.max(0.005);
                placed[i + 1].fade_in = fade_out;
                let _ = start;
            }
        }
        placed[i].end = end.max(placed[i].begin + 0.01);
        placed[i].fade_out = fade_out;
    }
    let total = placed.iter().map(|p| p.end).fold(origin, f32::max) - origin;
    let mut out = vec![0.0f32; (total * RATE as f32) as usize + 1];
    for p in &placed {
        let recording = bank.recording(&p.entry.file)?;
        let at = ((p.begin - origin) * RATE as f32) as usize;
        let length = ((p.end - p.begin) * RATE as f32) as usize;
        let begin = p.begin;
        let target = |sample: usize| pitch_at(begin + sample as f32 / RATE as f32);
        let mut sound = stretch(&recording, &p.entry, length, &target);
        fade(&mut sound, p.fade_in, p.fade_out);
        let at = at.min(out.len());
        for (slot, sample) in out[at..].iter_mut().zip(sound) {
            *slot += sample;
        }
    }
    Ok((out, lead_in))
}

fn fade(sound: &mut [f32], fade_in: f32, fade_out: f32) {
    let length = sound.len();
    let rise = ((fade_in * RATE as f32) as usize).clamp(1, length.max(1));
    for (n, sample) in sound.iter_mut().take(rise).enumerate() {
        *sample *= n as f32 / rise as f32;
    }
    let fall = ((fade_out * RATE as f32) as usize).clamp(1, length.max(1));
    for (n, sample) in sound.iter_mut().rev().take(fall).enumerate() {
        *sample *= n as f32 / fall as f32;
    }
}

/// Vocal-cord pulses in a recording: positions, and the length of each.
struct Pulses {
    marks: Vec<usize>,
    periods: Vec<usize>,
    /// Pitch of every frame, 0 without.
    voiced: Vec<f32>,
}

fn pulses(sound: &[f32]) -> Pulses {
    let small: Vec<f32> = sound
        .chunks(SHRINK)
        .map(|c| c.iter().sum::<f32>() / c.len() as f32)
        .collect();
    let voiced = pitch::track(&small, RATE / SHRINK as u32, FRAME / SHRINK);
    let mut marks = Vec::new();
    let mut periods = Vec::new();
    let period_at = |at: usize| {
        let hz = voiced.get(at / FRAME).copied().unwrap_or(0.0);
        (hz > 0.0).then_some((RATE as f32 / hz) as usize)
    };
    let mut at = 0;
    while at < sound.len() {
        let Some(period) = period_at(at) else {
            at += FRAME;
            continue;
        };
        // The strongest point near where the next pulse should be.
        let reach = period / 4;
        let from = at.saturating_sub(if marks.is_empty() { 0 } else { reach });
        let to = (at + if marks.is_empty() { period } else { reach }).min(sound.len());
        let peak = (from..to)
            .max_by(|&a, &b| sound[a].total_cmp(&sound[b]))
            .unwrap_or(at);
        if marks.last().is_some_and(|&last| peak <= last + period / 2) {
            at += period;
            continue;
        }
        marks.push(peak);
        periods.push(period);
        at = peak + period;
    }
    Pulses {
        marks,
        periods,
        voiced,
    }
}

/// The sound of an entry, `length` samples long, at the pitch `target`
/// gives for each sample (in Hz; 0 keeps the recording's).
fn stretch(
    recording: &[f32],
    entry: &Entry,
    length: usize,
    target: &dyn Fn(usize) -> f32,
) -> Vec<f32> {
    let (start, end) = span(entry, recording.len());
    let source = &recording[start..end];
    let mut out = vec![0.0f32; length];
    if source.len() < FRAME * 2 || length == 0 {
        return out;
    }
    let fixed = ((entry.consonant * RATE as f32 / 1000.0) as usize).min(source.len());
    // Where in the recording each moment of the result comes from.
    let rate = if length > fixed {
        (source.len() - fixed) as f32 / (length - fixed) as f32
    } else {
        1.0
    };
    let from = |t: usize| -> usize {
        if t < fixed {
            t
        } else {
            fixed + ((t - fixed) as f32 * rate) as usize
        }
        .min(source.len() - 1)
    };
    let pulses = pulses(source);
    let hop = FRAME;
    let window = |n: usize, width: usize| {
        0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / width as f32).cos()
    };
    let mut t = 0;
    while t < length {
        let s = from(t);
        let voiced = pulses.voiced.get(s / FRAME).is_some_and(|hz| *hz > 0.0);
        let near = pulses.marks.partition_point(|&m| m < s);
        let mark = [near.checked_sub(1), Some(near)]
            .into_iter()
            .flatten()
            .filter(|&i| i < pulses.marks.len())
            .min_by_key(|&i| pulses.marks[i].abs_diff(s));
        let hz = target(t);
        match mark.filter(|&i| voiced && pulses.marks[i].abs_diff(s) < pulses.periods[i] * 2) {
            Some(i) => {
                // One pulse, two periods wide, placed at the wanted spacing.
                let (centre, period) = (pulses.marks[i], pulses.periods[i]);
                let spacing = if hz > 0.0 {
                    (RATE as f32 / hz) as usize
                } else {
                    period
                };
                let spacing = spacing.clamp(period / 3, period * 3).max(8);
                let gain = (spacing as f32 / period as f32).min(1.5);
                let width = period * 2;
                for n in 0..width {
                    let (Some(src), Some(dst)) = (
                        (centre + n).checked_sub(period),
                        (t + n).checked_sub(period),
                    ) else {
                        continue;
                    };
                    if src < source.len() && dst < length {
                        out[dst] += source[src] * window(n, width) * gain;
                    }
                }
                t += spacing;
            }
            None => {
                // Breath and hiss: pieces at their place, without pitch.
                let width = hop * 2;
                for n in 0..width {
                    let (Some(src), Some(dst)) =
                        ((s + n).checked_sub(hop), (t + n).checked_sub(hop))
                    else {
                        continue;
                    };
                    if src < source.len() && dst < length {
                        out[dst] += source[src] * window(n, width);
                    }
                }
                t += hop;
            }
        }
    }
    out
}

/// Speech at `rate` with its pitch moved by `semitones`, keeping its length
/// and the shape of its sounds (formants): each pulse of the voice is
/// spaced out or closed up, as UTAU banks are.
pub fn repitch(sound: &[f32], rate: u32, semitones: f32) -> Vec<f32> {
    if semitones.abs() < 0.01 || sound.is_empty() {
        return sound.to_vec();
    }
    let higher = (semitones / 12.0).exp2();
    let at_rate = super::bank::resample(sound, rate, RATE);
    let whole = Entry {
        file: std::path::PathBuf::new(),
        offset: 0.0,
        consonant: 0.0,
        cutoff: 0.0,
        preutterance: 0.0,
        overlap: 0.0,
    };
    let voiced = pulses(&at_rate).voiced;
    let target = |t: usize| voiced.get(t / FRAME).map_or(0.0, |hz| hz * higher);
    let moved = stretch(&at_rate, &whole, at_rate.len(), &target);
    let mut out = super::bank::resample(&moved, RATE, rate);
    out.resize(sound.len(), 0.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repitching_keeps_the_length() {
        let sound = voice(150.0, 1.0);
        let up = repitch(&sound, RATE, 7.0);
        assert_eq!(up.len(), sound.len());
        let hz = pitch::median(&pitch::track(&up, RATE, FRAME)).unwrap();
        let wanted = 150.0 * (7.0f32 / 12.0).exp2();
        assert!((hz / wanted - 1.0).abs() < 0.04, "{hz} Hz");
        let down = repitch(&voice(200.0, 1.0), RATE, -12.0);
        let hz = pitch::median(&pitch::track(&down, RATE, FRAME)).unwrap();
        assert!((hz / 100.0 - 1.0).abs() < 0.04, "{hz} Hz");
    }

    fn voice(hz: f32, seconds: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|n| {
                let t = n as f32 / RATE as f32;
                (1..8)
                    .map(|k| (t * hz * k as f32 * std::f32::consts::TAU).sin() / k as f32)
                    .sum::<f32>()
                    * 0.2
            })
            .collect()
    }

    fn pitch_of(sound: &[f32]) -> f32 {
        let small: Vec<f32> = sound.chunks(2).map(|c| c[0]).collect();
        pitch::median(&pitch::track(&small, RATE / 2, 441)).unwrap_or(0.0)
    }

    fn entry() -> Entry {
        Entry {
            file: "x.wav".into(),
            offset: 100.0,
            consonant: 50.0,
            cutoff: -500.0,
            preutterance: 60.0,
            overlap: 20.0,
        }
    }

    #[test]
    fn sounds_are_moved_and_stretched() {
        let recording = voice(200.0, 1.0);
        for (hz, seconds) in [(200.0, 0.5), (300.0, 0.5), (130.0, 1.2), (250.0, 0.2)] {
            let length = (seconds * RATE as f32) as usize;
            let out = stretch(&recording, &entry(), length, &|_| hz);
            assert_eq!(out.len(), length);
            let found = pitch_of(&out);
            assert!(
                (found - hz).abs() < hz * 0.03,
                "{hz} Hz for {seconds} s: {found}"
            );
            // About as loud as the recording.
            let level = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
            let ratio = level(&out[length / 4..length * 3 / 4]) / level(&recording);
            assert!((0.7..1.4).contains(&ratio), "{hz} Hz: {ratio}");
        }
    }

    #[test]
    fn long_leads_are_fitted_in() {
        // A CVVC “a s”: 494 ms of vowel before the consonant.
        let vc = Entry {
            file: std::path::PathBuf::new(),
            offset: 1004.0,
            consonant: 494.0,
            cutoff: -559.0,
            preutterance: 494.0,
            overlap: 165.0,
        };
        // After a syllable 0.2 s long, it may reach back 0.1 s, less the
        // blend: both shrink, and the recording loses as much from its start.
        let fitted = fit(&vc, 0.2);
        let reach = fitted.preutterance - fitted.overlap;
        assert!((reach - 100.0).abs() < 0.01, "{fitted:?}");
        let cut = vc.preutterance - fitted.preutterance;
        assert!((fitted.offset - (vc.offset + cut)).abs() < 0.01);
        assert!((fitted.offset + fitted.preutterance - 1498.0).abs() < 0.01);
        assert!((fitted.cutoff - (vc.cutoff + cut)).abs() < 0.01);
        // With room, nothing changes.
        assert_eq!(fit(&vc, 1.0), vc);
    }
}
