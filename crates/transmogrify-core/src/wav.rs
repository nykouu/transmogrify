//! Minimal WAV reading and writing.
//!
//! Reads PCM (8, 16, 24 or 32 bit) and 32-bit float files with any number
//! of channels, mixed down to mono. Writes mono 16-bit PCM.

use std::io::Write as _;
use std::path::Path;

use anyhow::{anyhow, bail, Context as _, Result};

/// Mono audio with its sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl Audio {
    pub fn seconds(&self) -> f32 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.samples.len() as f32 / self.sample_rate as f32
        }
    }
}

pub fn read(path: &Path) -> Result<Audio> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse(&bytes).with_context(|| format!("{} is not a WAV file this app can read", path.display()))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

pub fn parse(bytes: &[u8]) -> Result<Audio> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("missing RIFF/WAVE header");
    }
    let mut format = None;
    let mut data = None;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32_at(bytes, at + 4).unwrap_or(0) as usize;
        let body = at + 8;
        let end = body.saturating_add(size).min(bytes.len());
        match id {
            b"fmt " => {
                let mut tag = u16_at(bytes, body).ok_or_else(|| anyhow!("short fmt chunk"))?;
                let channels = u16_at(bytes, body + 2).ok_or_else(|| anyhow!("short fmt chunk"))?;
                let rate = u32_at(bytes, body + 4).ok_or_else(|| anyhow!("short fmt chunk"))?;
                let bits = u16_at(bytes, body + 14).ok_or_else(|| anyhow!("short fmt chunk"))?;
                // WAVE_FORMAT_EXTENSIBLE keeps the real format in a sub-field.
                if tag == 0xFFFE {
                    tag = u16_at(bytes, body + 24).unwrap_or(1);
                }
                format = Some((tag, channels, rate, bits));
            }
            b"data" => data = Some(&bytes[body..end]),
            _ => {}
        }
        // Chunks are padded to an even size.
        at = body.saturating_add(size).saturating_add(size & 1);
    }

    let (tag, channels, sample_rate, bits) = format.ok_or_else(|| anyhow!("no fmt chunk"))?;
    let data = data.ok_or_else(|| anyhow!("no data chunk"))?;
    if channels == 0 || sample_rate == 0 {
        bail!("invalid channel count or sample rate");
    }
    let width = usize::from(bits / 8);
    let decode: fn(&[u8]) -> f32 = match (tag, bits) {
        (1, 8) => |b| (f32::from(b[0]) - 128.0) / 128.0,
        (1, 16) => |b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0,
        (1, 24) => |b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (1, 32) => |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (3, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        _ => bail!("unsupported encoding (format {tag}, {bits} bit)"),
    };

    let channels = usize::from(channels);
    let samples = data
        .chunks_exact(width * channels)
        .map(|frame| frame.chunks_exact(width).map(decode).sum::<f32>() / channels as f32)
        .collect();
    Ok(Audio {
        samples,
        sample_rate,
    })
}

/// Encodes mono 16-bit PCM.
pub fn encode(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

pub fn write(path: &Path, samples: &[f32], sample_rate: u32) -> Result<()> {
    let mut file =
        std::fs::File::create(path).with_context(|| format!("cannot write {}", path.display()))?;
    file.write_all(&encode(samples, sample_rate))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_mono_16_bit() {
        let samples = [0.0, 0.5, -0.5, 0.25];
        let audio = parse(&encode(&samples, 22_050)).unwrap();
        assert_eq!(audio.sample_rate, 22_050);
        assert_eq!(audio.samples.len(), 4);
        for (a, b) in audio.samples.iter().zip(samples) {
            assert!((a - b).abs() < 0.001);
        }
    }

    #[test]
    fn mixes_stereo_down_to_mono() {
        // Hand-built stereo 16-bit file: frames (L=16384, R=0) twice.
        let mut bytes = encode(&[0.0; 4], 48_000);
        bytes[22] = 2; // channels
        bytes[44..52].copy_from_slice(&[0, 0x40, 0, 0, 0, 0x40, 0, 0]);
        let audio = parse(&bytes).unwrap();
        assert_eq!(audio.samples.len(), 2);
        assert!((audio.samples[0] - 0.25).abs() < 0.001);
    }

    #[test]
    fn rejects_other_files() {
        assert!(parse(b"not a wav file at all").is_err());
        assert!(parse(&[]).is_err());
    }
}
