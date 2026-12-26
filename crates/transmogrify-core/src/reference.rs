//! Prepares a voice sample for cloning.
//!
//! A cloned voice copies everything about its sample: the silence before
//! it, the hum behind it, the word cut off at the end. This picks the best
//! stretch of speech, cleans it if needed, and writes down what is said,
//! which the voice model needs to line sounds up with words.

use std::path::Path;

use anyhow::{bail, Context as _, Result};
use sherpa_onnx::LinearResampler;

use crate::denoise::{Cleaner, NoiseSuppression};
use crate::stt::{load_vad, quietest_cut, Transcriber, STT_RATE};
use crate::tts::ReferenceClip;
use crate::SAMPLE_RATE;

/// Longest stretch used. More is slower and does not sound more alike.
const MAX_SECS: f32 = 8.0;
/// Pauses inside the sample are shortened to this many seconds. The voice
/// takes its pace from the sample as a whole, so pauses would make it drawl.
const KEEP_PAUSE_SECS: f32 = 0.12;
/// Quiet kept around the speech.
const MARGIN: usize = STT_RATE as usize / 10;
/// Samples with less distance between speech and background (dB) than this
/// are cleaned first. Better ones are left alone, since cleaning costs a
/// little of the voice's character.
const CLEAN_ENOUGH_DB: f32 = 30.0;

/// Returns the part of `clip` to imitate, with its transcript.
pub fn prepare(
    clip: &ReferenceClip,
    models_root: &Path,
    transcriber: &Transcriber,
) -> Result<ReferenceClip> {
    let mut samples = clip.samples.clone();
    let mut rate = clip.sample_rate;
    let mut speech = resample(&samples, rate, STT_RATE)?;
    let mut segments = find_speech(&speech, models_root)?;

    let at =
        |index: usize, rate: u32| (index as u64 * u64::from(rate) / u64::from(STT_RATE)) as usize;
    if distance_db(&speech, &segments) < CLEAN_ENOUGH_DB {
        match Cleaner::load(models_root, NoiseSuppression::Normal) {
            Ok(mut cleaner) => {
                // Only the part that will be used, with some room around it
                // for the denoiser to settle.
                let (start, end) = best_stretch(&segments).unwrap_or((0, speech.len()));
                let longest = (MAX_SECS * 1.5 * STT_RATE as f32) as usize;
                let start = start.saturating_sub(STT_RATE as usize);
                let end = (end + STT_RATE as usize / 2).min(start + longest);
                let from = at(start, rate).min(samples.len());
                let to = at(end, rate).min(samples.len());
                samples = cleaner.process(&resample(&samples[from..to], rate, SAMPLE_RATE)?);
                // Push the last of the audio out of the denoiser.
                samples.extend(cleaner.process(&vec![0.0; SAMPLE_RATE as usize / 5]));
                rate = SAMPLE_RATE;
                speech = resample(&samples, rate, STT_RATE)?;
                segments = find_speech(&speech, models_root)?;
            }
            Err(err) => log::warn!("using the voice sample as it is: {err:#}"),
        }
    }

    let Some((start, end)) = best_stretch(&segments) else {
        bail!("no speech was found in the voice sample");
    };
    let limit = start + (MAX_SECS * STT_RATE as f32) as usize;
    let end = if end > limit {
        // One long run without a pause: cut between two words.
        start + quietest_cut(&speech[start..limit])
    } else {
        (end + MARGIN).min(speech.len())
    };
    let start = start.saturating_sub(MARGIN);

    let text = transcriber.transcribe(&speech[start..end]);
    if text.is_empty() {
        bail!("the voice sample could not be understood");
    }
    let mut samples = shorten_pauses(
        &samples[at(start, rate).min(samples.len())..at(end, rate).min(samples.len())],
        rate,
    );
    samples = shorten_pauses(&samples, rate);
    fade_edges(&mut samples, rate as usize / 100);
    log::info!(
        "voice sample: using {:.1} s, “{text}”",
        samples.len() as f32 / rate as f32
    );
    Ok(ReferenceClip {
        samples,
        sample_rate: rate,
        text: Some(text),
    })
}

fn resample(samples: &[f32], from: u32, to: u32) -> Result<Vec<f32>> {
    if from == to || samples.is_empty() {
        return Ok(samples.to_vec());
    }
    let resampler = LinearResampler::create(from as i32, to as i32)
        .context("could not convert the voice sample")?;
    Ok(resampler.resample(samples, true))
}

/// Start and end of every stretch of speech.
fn find_speech(samples: &[f32], models_root: &Path) -> Result<Vec<(usize, usize)>> {
    let vad = load_vad(models_root, 0.25)?;
    let mut segments = Vec::new();
    let mut collect = || {
        while let Some(segment) = vad.front() {
            let start = segment.start().max(0) as usize;
            segments.push((start, (start + segment.n() as usize).min(samples.len())));
            vad.pop();
        }
    };
    for window in samples.chunks(512) {
        vad.accept_waveform(window);
        collect();
    }
    vad.flush();
    collect();
    Ok(segments)
}

/// Level difference between the speech and what is around it. Infinite if
/// there is nothing around it to compare with.
fn distance_db(samples: &[f32], segments: &[(usize, usize)]) -> f32 {
    let power = |parts: &mut dyn Iterator<Item = &[f32]>| {
        let (mut sum, mut count) = (0.0, 0);
        for part in parts {
            sum += part.iter().map(|s| s * s).sum::<f32>();
            count += part.len();
        }
        (count >= STT_RATE as usize / 5).then_some(sum / count as f32)
    };
    let inside = power(&mut segments.iter().map(|&(a, b)| &samples[a..b]));
    let mut gaps = Vec::new();
    let mut last = 0;
    for &(start, end) in segments {
        gaps.push(&samples[last.min(start)..start]);
        last = end;
    }
    gaps.push(&samples[last.min(samples.len())..]);
    let outside = power(&mut gaps.into_iter());
    match (inside, outside) {
        (Some(inside), Some(outside)) => 10.0 * (inside / outside.max(1e-12)).log10(),
        _ => f32::INFINITY,
    }
}

/// The run of neighbouring segments with the most speech that still fits.
fn best_stretch(segments: &[(usize, usize)]) -> Option<(usize, usize)> {
    let max = (MAX_SECS * STT_RATE as f32) as usize;
    let mut best: Option<(usize, (usize, usize))> = None;
    for first in 0..segments.len() {
        let mut spoken = 0;
        for last in first..segments.len() {
            spoken += segments[last].1 - segments[last].0;
            let stretch = (segments[first].0, segments[last].1);
            if stretch.1 - stretch.0 > max && last > first {
                break;
            }
            let useful = spoken.min(max);
            if best.is_none_or(|(most, _)| useful > most) {
                best = Some((useful, stretch));
            }
        }
    }
    best.map(|(_, stretch)| stretch)
}

/// Cuts the middle out of every pause longer than [`KEEP_PAUSE_SECS`].
fn shorten_pauses(samples: &[f32], rate: u32) -> Vec<f32> {
    let frame = (rate as usize / 100).max(1);
    let frames: Vec<&[f32]> = samples.chunks(frame).collect();
    let powers: Vec<f32> = frames
        .iter()
        .map(|f| f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32)
        .collect();
    let mut sorted = powers.clone();
    sorted.sort_by(f32::total_cmp);
    // Quiet means 32 dB below the loud parts.
    let threshold = sorted
        .get(sorted.len() * 9 / 10)
        .map_or(0.0, |p| p * 6.3e-4);
    let keep = (KEEP_PAUSE_SECS * 100.0) as usize;

    let mut out = Vec::with_capacity(samples.len());
    let mut at = 0;
    while at < frames.len() {
        let quiet = powers[at] < threshold;
        let end = (at..frames.len())
            .find(|&i| (powers[i] < threshold) != quiet)
            .unwrap_or(frames.len());
        if quiet && end - at > keep {
            let half = keep / 2;
            for f in frames[at..at + half].iter().chain(&frames[end - half..end]) {
                out.extend_from_slice(f);
            }
        } else {
            for f in &frames[at..end] {
                out.extend_from_slice(f);
            }
        }
        at = end;
    }
    out
}

fn fade_edges(samples: &mut [f32], length: usize) {
    let length = length.min(samples.len() / 2);
    let last = samples.len().saturating_sub(1);
    for i in 0..length {
        let gain = i as f32 / length as f32;
        samples[i] *= gain;
        samples[last - i] *= gain;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = STT_RATE as usize;

    #[test]
    fn picks_the_fullest_stretch_that_fits() {
        assert_eq!(best_stretch(&[]), None);
        // A stray word, then a good run, then one that would not fit.
        let segments = [
            (0, S / 2),
            (5 * S, 8 * S),
            (9 * S, 12 * S),
            (13 * S, 20 * S),
        ];
        assert_eq!(best_stretch(&segments), Some((13 * S, 20 * S)));
        let segments = [
            (0, S / 2),
            (5 * S, 8 * S),
            (9 * S, 13 * S),
            (20 * S, 21 * S),
        ];
        assert_eq!(best_stretch(&segments), Some((5 * S, 13 * S)));
        // One endless segment is still usable.
        assert_eq!(best_stretch(&[(0, 30 * S)]), Some((0, 30 * S)));
    }

    #[test]
    fn long_pauses_are_shortened_and_short_ones_kept() {
        let mut samples = vec![0.2; 3 * S];
        samples[S..S + S / 2].fill(0.0);
        samples[2 * S..2 * S + S / 20].fill(0.0);
        let out = shorten_pauses(&samples, STT_RATE);
        let removed = (samples.len() - out.len()) as f32 / S as f32;
        assert!(
            (removed - (0.5 - KEEP_PAUSE_SECS)).abs() < 0.02,
            "{removed}"
        );
        assert!(shorten_pauses(&[], STT_RATE).is_empty());
    }

    #[test]
    fn tells_clean_from_noisy() {
        let mut samples = vec![0.0001; 3 * S];
        samples[S..2 * S].fill(0.1);
        assert!(distance_db(&samples, &[(S, 2 * S)]) > CLEAN_ENOUGH_DB);
        samples[..S].fill(0.01);
        assert!(distance_db(&samples, &[(S, 2 * S)]) < CLEAN_ENOUGH_DB);
        assert_eq!(distance_db(&samples, &[(0, 3 * S)]), f32::INFINITY);
    }
}
