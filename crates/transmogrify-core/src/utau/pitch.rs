//! How high a voice is, moment by moment (YIN).

/// Lowest and highest pitch looked for, in Hz.
const LOWEST: f32 = 60.0;
const HIGHEST: f32 = 900.0;
/// Below this, a frame has a pitch at all.
const THRESHOLD: f32 = 0.2;

/// The pitch of every `hop` samples, 0 where there is none.
pub fn track(samples: &[f32], rate: u32, hop: usize) -> Vec<f32> {
    let longest = (rate as f32 / LOWEST) as usize;
    let shortest = (rate as f32 / HIGHEST) as usize;
    let window = longest;
    let frames = samples.len() / hop.max(1);
    let mut difference = vec![0.0f32; longest + 1];
    (0..frames)
        .map(|frame| {
            let centre = frame * hop + hop / 2;
            let start = centre.saturating_sub(window);
            if start + window + longest > samples.len() {
                return 0.0;
            }
            let piece = &samples[start..start + window + longest];
            let energy: f32 = piece[..window].iter().map(|s| s * s).sum::<f32>() / window as f32;
            if energy < 1e-6 {
                return 0.0;
            }
            for (lag, slot) in difference.iter_mut().enumerate().skip(1) {
                *slot = piece[..window]
                    .iter()
                    .zip(&piece[lag..lag + window])
                    .map(|(a, b)| (a - b) * (a - b))
                    .sum();
            }
            // Normalized by the mean so far.
            let mut sum = 0.0;
            let mut best = None;
            for lag in 1..=longest {
                sum += difference[lag];
                let normal = difference[lag] * lag as f32 / sum.max(1e-12);
                difference[lag] = normal;
                if lag > shortest
                    && best.is_none()
                    && difference[lag - 1] < THRESHOLD
                    && difference[lag - 1] <= normal
                {
                    best = Some(lag - 1);
                }
            }
            let Some(lag) = best.filter(|lag| *lag > shortest) else {
                return 0.0;
            };
            // Between the samples.
            let (a, b, c) = (difference[lag - 1], difference[lag], difference[lag + 1]);
            let bend = a - 2.0 * b + c;
            let shift = if bend.abs() > 1e-9 {
                0.5 * (a - c) / bend
            } else {
                0.0
            };
            rate as f32 / (lag as f32 + shift.clamp(-1.0, 1.0))
        })
        .collect()
}

/// Fills frames without a pitch from their neighbours, and removes jumps
/// of an octave that last a frame or two. `None` if there is no pitch at
/// all.
pub fn smooth(track: &[f32]) -> Option<Vec<f32>> {
    let known: Vec<usize> = (0..track.len()).filter(|&i| track[i] > 0.0).collect();
    if known.is_empty() {
        return None;
    }
    let mut out = vec![0.0; track.len()];
    for (i, slot) in out.iter_mut().enumerate() {
        let after = known.partition_point(|&k| k < i);
        *slot = match (after.checked_sub(1).map(|n| known[n]), known.get(after)) {
            (_, Some(&next)) if next == i => track[i],
            (Some(before), Some(&next)) => {
                let share = (i - before) as f32 / (next - before) as f32;
                (track[before].ln() * (1.0 - share) + track[next].ln() * share).exp()
            }
            (Some(before), None) => track[before],
            (None, Some(&next)) => track[next],
            (None, None) => 0.0,
        };
    }
    // A median of five, then a light average.
    let median: Vec<f32> = (0..out.len())
        .map(|i| {
            let mut near: Vec<f32> = out[i.saturating_sub(2)..(i + 3).min(out.len())].to_vec();
            near.sort_by(f32::total_cmp);
            near[near.len() / 2]
        })
        .collect();
    Some(
        (0..median.len())
            .map(|i| {
                let near = &median[i.saturating_sub(1)..(i + 2).min(median.len())];
                (near.iter().map(|hz| hz.ln()).sum::<f32>() / near.len() as f32).exp()
            })
            .collect(),
    )
}

/// The middle of the pitches found.
pub fn median(track: &[f32]) -> Option<f32> {
    let mut voiced: Vec<f32> = track.iter().copied().filter(|hz| *hz > 0.0).collect();
    voiced.sort_by(f32::total_cmp);
    voiced.get(voiced.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_pitch_of_a_voice() {
        let rate = 16_000;
        for hz in [90.0, 150.0, 400.0] {
            // Overtones, like a voice.
            let samples: Vec<f32> = (0..rate)
                .map(|n| {
                    let t = n as f32 / rate as f32;
                    (1..6)
                        .map(|k| (t * hz * k as f32 * std::f32::consts::TAU).sin() / k as f32)
                        .sum::<f32>()
                        * 0.3
                })
                .collect();
            let found = track(&samples, rate, 160);
            let middle = median(&found).unwrap();
            assert!((middle - hz).abs() < hz * 0.01, "{hz}: {middle}");
        }
        let silence = track(&vec![0.0; 16_000], rate, 160);
        assert!(silence.iter().all(|hz| *hz == 0.0) && smooth(&silence).is_none());
        let filled = smooth(&[0.0, 100.0, 0.0, 0.0, 400.0, 0.0]).unwrap();
        let rising = filled.windows(2).all(|w| w[1] >= w[0]);
        assert!(
            rising && filled[0] < 140.0 && filled[5] > 350.0,
            "{filled:?}"
        );
    }
}
