//! Messages between the app and a plugin host process.
//!
//! Each message is a little-endian length, a type byte and the content:
//! raw 32-bit float samples for audio, JSON for everything else.

use std::io::{Read, Write};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::{PluginInfo, PluginRef};

const AUDIO: u8 = 0;
const JSON: u8 = 1;
/// Nothing sensible is larger than this (plugin states can be big).
const MAX_BYTES: usize = 256 * 1024 * 1024;

/// From the app to the plugin.
#[derive(Debug, Serialize, Deserialize)]
pub enum ToHost {
    Load {
        plugin: PluginRef,
        /// A state saved earlier, in base64.
        state: Option<String>,
    },
    SetParam {
        id: u32,
        value: f64,
    },
    OpenEditor,
    CloseEditor,
}

/// From the plugin to the app.
#[derive(Debug, Serialize, Deserialize)]
pub enum FromHost {
    Loaded(PluginInfo),
    Failed(String),
    /// Values that changed, with how the plugin writes them.
    Changed(Vec<(u32, f64, String)>),
    /// The plugin's settings, to be handed back on the next load.
    State(String),
}

pub enum Frame<T> {
    Audio(Vec<f32>),
    Message(T),
}

fn write_frame(out: &mut impl Write, kind: u8, content: &[u8]) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(content.len() + 5);
    bytes.extend_from_slice(&(content.len() as u32).to_le_bytes());
    bytes.push(kind);
    bytes.extend_from_slice(content);
    out.write_all(&bytes)?;
    out.flush()
}

pub fn write_audio(out: &mut impl Write, samples: &[f32]) -> std::io::Result<()> {
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    write_frame(out, AUDIO, &bytes)
}

pub fn write_message(out: &mut impl Write, message: &impl Serialize) -> std::io::Result<()> {
    write_frame(out, JSON, &serde_json::to_vec(message)?)
}

pub fn read<T: DeserializeOwned>(from: &mut impl Read) -> std::io::Result<Frame<T>> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let length = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if length > MAX_BYTES {
        return Err(std::io::Error::other("oversized message"));
    }
    let mut content = vec![0; length];
    from.read_exact(&mut content)?;
    Ok(if head[4] == AUDIO {
        Frame::Audio(
            content
                .as_chunks()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect(),
        )
    } else {
        Frame::Message(serde_json::from_slice(&content)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe() {
        let mut pipe = Vec::new();
        write_audio(&mut pipe, &[0.5, -1.0]).unwrap();
        write_message(&mut pipe, &ToHost::SetParam { id: 7, value: 0.25 }).unwrap();
        let mut from = pipe.as_slice();
        match read::<ToHost>(&mut from).unwrap() {
            Frame::Audio(samples) => assert_eq!(samples, [0.5, -1.0]),
            Frame::Message(_) => panic!("expected audio"),
        }
        match read::<ToHost>(&mut from).unwrap() {
            Frame::Message(ToHost::SetParam { id, value }) => assert_eq!((id, value), (7, 0.25)),
            _ => panic!("expected a message"),
        }
        assert!(read::<ToHost>(&mut from).is_err());
        assert!(read::<ToHost>(&mut [255u8; 5].as_slice()).is_err());
    }
}
