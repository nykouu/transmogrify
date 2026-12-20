//! A recreation of the classic MacinTalk formant voices (Fred, Ralph,
//! Zarvox and friends): Joe Hahn's Whackintalk (MIT,
//! <https://github.com/joehahndev/whackintalk>), ported from TypeScript.
//! Nothing is sampled; every sound comes from resonator coefficients.

pub(crate) mod g2p;
mod klatt;
mod normalize;
mod phonemes;
mod prosody;

use std::sync::OnceLock;

use regex::Regex;

use klatt::{normalise, Synth, DEFAULT_SEED, FRAME_MS};
use phonemes::parse_phone;
use prosody::{build_elements, render_frames, Terminal, Unit, VOICES};

pub use prosody::Voice;

pub const SAMPLE_RATE: u32 = 22_050;

pub fn voices() -> &'static [Voice] {
    VOICES
}

pub fn voice(id: &str) -> Option<&'static Voice> {
    let wanted: String = id
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .collect();
    VOICES.iter().find(|v| v.id == wanted)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Params {
    rate: f64,
    base_pitch: f64,
    pitch_mod: f64,
    volume: f64,
}

struct Span {
    phonemes: bool,
    text: String,
    params: Params,
    silence_before: f64,
}

/// Apple's `[[rate 160]]`-style commands, splitting the text into spans.
fn parse_markup(text: &str, defaults: Params) -> Vec<Span> {
    static COMMAND: OnceLock<Regex> = OnceLock::new();
    let command = COMMAND
        .get_or_init(|| Regex::new(r"\[\[\s*([a-zA-Z]{4})\s*([^\]]*?)\s*\]\]").expect("valid"));
    let mut spans = Vec::new();
    let mut params = defaults;
    let mut phonemes = false;
    let mut buffer = String::new();
    let mut silence = 0.0;
    let mut flush = |buffer: &mut String, silence: &mut f64, phonemes: bool, params: Params| {
        if buffer.trim().is_empty() && *silence == 0.0 {
            buffer.clear();
            return;
        }
        spans.push(Span {
            phonemes,
            text: std::mem::take(buffer),
            params,
            silence_before: *silence,
        });
        *silence = 0.0;
    };
    let number = |s: &str| {
        let s = s.trim();
        if s.is_empty() {
            Some(0.0)
        } else {
            s.parse::<f64>().ok().filter(|v| v.is_finite())
        }
    };
    let mut last = 0;
    for m in command.captures_iter(text) {
        let whole = m.get(0).expect("match");
        buffer.push_str(&text[last..whole.start()]);
        last = whole.end();
        let arg = &m[2];
        match m[1].to_lowercase().as_str() {
            "rate" => {
                if let Some(v) = number(arg).filter(|v| *v != params.rate) {
                    flush(&mut buffer, &mut silence, phonemes, params);
                    params.rate = v.clamp(40.0, 600.0);
                }
            }
            "pbas" => {
                if let Some(v) = number(arg).filter(|v| *v != params.base_pitch) {
                    flush(&mut buffer, &mut silence, phonemes, params);
                    params.base_pitch = v.clamp(30.0, 500.0);
                }
            }
            "pmod" => {
                if let Some(v) = number(arg).filter(|v| *v != params.pitch_mod) {
                    flush(&mut buffer, &mut silence, phonemes, params);
                    params.pitch_mod = v.clamp(0.0, 200.0);
                }
            }
            "volm" => {
                if let Some(v) = number(arg) {
                    flush(&mut buffer, &mut silence, phonemes, params);
                    params.volume = v.clamp(0.0, 1.0);
                }
            }
            "slnc" => {
                if let Some(v) = number(arg) {
                    flush(&mut buffer, &mut silence, phonemes, params);
                    silence += v.clamp(0.0, 60_000.0);
                }
            }
            "rset" => {
                flush(&mut buffer, &mut silence, phonemes, params);
                params = defaults;
            }
            "inpt" => {
                let next = arg.trim().to_uppercase() == "PHON";
                if next != phonemes {
                    flush(&mut buffer, &mut silence, phonemes, params);
                    phonemes = next;
                }
            }
            "emph" => buffer.push(if arg.trim().starts_with('-') {
                g2p::EMPH_DOWN
            } else {
                g2p::EMPH_UP
            }),
            _ => {}
        }
    }
    buffer.push_str(&text[last..]);
    flush(&mut buffer, &mut silence, phonemes, params);
    spans
}

/// `[[inpt PHON]]` text: ARPAbet, `_` for a pause.
fn phoneme_units(text: &str) -> (Vec<Unit>, Vec<(usize, Terminal)>) {
    let mut units = Vec::new();
    for token in text.split_whitespace() {
        if token == "_" || token == "," {
            units.push(Unit::Pause(180.0));
            continue;
        }
        let (key, stress) = parse_phone(token);
        if key != "_" {
            units.push(Unit::Phone {
                key,
                stress,
                phrase: 0,
                emphasis: 0,
            });
        }
    }
    (units, vec![(0, Terminal::Fall)])
}

/// How to speak, besides the voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Words per minute; `None` is the voice's own.
    pub rate: Option<f64>,
    /// Hz; `None` is the voice's own.
    pub pitch: Option<f64>,
}

/// Speaks `text`: mono samples at [`SAMPLE_RATE`], peaking near 0.89.
pub fn speak(text: &str, voice: &Voice, options: Options) -> Vec<f32> {
    let defaults = Params {
        rate: options.rate.unwrap_or(voice.rate),
        base_pitch: options.pitch.unwrap_or(voice.base_pitch),
        pitch_mod: voice.pitch_mod,
        volume: 1.0,
    };
    let per_frame = (f64::from(SAMPLE_RATE) * FRAME_MS / 1000.0 + 0.5).floor() as usize;
    let mut synth = Synth::new(f64::from(SAMPLE_RATE), voice.flutter, DEFAULT_SEED);
    let mut samples: Vec<f32> = Vec::new();
    for span in parse_markup(text, defaults) {
        if span.silence_before > 0.0 {
            let count =
                (span.silence_before / 1000.0 * f64::from(SAMPLE_RATE) + 0.5).floor() as usize;
            samples.resize(samples.len() + count, 0.0);
        }
        let (units, terminals) = if span.phonemes {
            phoneme_units(&span.text)
        } else {
            g2p::phonemize(&span.text)
        };
        if units.is_empty() {
            continue;
        }
        let span_voice = Voice {
            base_pitch: span.params.base_pitch,
            pitch_mod: span.params.pitch_mod,
            ..voice.clone()
        };
        let elements = build_elements(&units, &span_voice, span.params.rate);
        let frames = render_frames(&elements, &span_voice, &terminals);
        let start = samples.len();
        synth.render(&frames, per_frame, &mut samples);
        let gain = span.params.volume * voice.gain;
        if gain != 1.0 {
            for s in &mut samples[start..] {
                *s = (f64::from(*s) * gain) as f32;
            }
        }
    }
    normalise(&mut samples, 0.89);
    samples
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How Whackintalk's `analyse` writes phonemes, span by span.
    fn phonemes(text: &str) -> String {
        let voice = voice("fred").unwrap();
        let defaults = Params {
            rate: voice.rate,
            base_pitch: voice.base_pitch,
            pitch_mod: voice.pitch_mod,
            volume: 1.0,
        };
        parse_markup(text, defaults)
            .iter()
            .map(|span| {
                let (units, _) = if span.phonemes {
                    phoneme_units(&span.text)
                } else {
                    g2p::phonemize(&span.text)
                };
                units
                    .iter()
                    .map(|u| match u {
                        Unit::Phone { key, stress, .. } if *stress > 0 => format!("{key}{stress}"),
                        Unit::Phone { key, .. } => key.to_string(),
                        Unit::Pause(_) => "_".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }

    /// Compares with Whackintalk itself: `WHACKINTALK_REFERENCE` names a
    /// folder of its output (see the comparison script in the history).
    #[test]
    #[ignore]
    fn sounds_like_the_original() {
        let dir = std::path::PathBuf::from(std::env::var("WHACKINTALK_REFERENCE").unwrap());
        let texts: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("texts.json")).unwrap())
                .unwrap();
        let mut worst = 0f32;
        let mut failed = 0;
        for (i, text) in texts.iter().enumerate() {
            let expected = std::fs::read_to_string(dir.join(format!("{i}.phon"))).unwrap();
            let got = phonemes(text);
            if got != expected {
                println!("phonemes {i}:\n  want {expected}\n  got  {got}");
                failed += 1;
            }
            for v in VOICES {
                let bytes = std::fs::read(dir.join(format!("{i}_{}.f32", v.id))).unwrap();
                let want: Vec<f32> = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect();
                let got = speak(
                    text,
                    v,
                    Options {
                        rate: None,
                        pitch: None,
                    },
                );
                if got.len() != want.len() {
                    println!("{i} {}: {} samples, want {}", v.id, got.len(), want.len());
                    failed += 1;
                    continue;
                }
                let diff = got
                    .iter()
                    .zip(&want)
                    .fold(0f32, |m, (a, b)| m.max((a - b).abs()));
                worst = worst.max(diff);
                if diff > 1e-4 {
                    println!("{i} {}: differs by {diff}", v.id);
                    failed += 1;
                }
            }
        }
        println!("largest difference {worst}");
        assert_eq!(failed, 0);
    }
}
