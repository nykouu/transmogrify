//! SharpVox, a formant voice in the manner of DECtalk, built from
//! `sharpvox/` (C++, MIT) by the build script.

use std::ffi::{c_void, CString};

use anyhow::{bail, Result};

extern "C" {
    fn tm_sharpvox_new() -> *mut c_void;
    fn tm_sharpvox_free(handle: *mut c_void);
    fn tm_sharpvox_sample_rate(handle: *mut c_void) -> i32;
    fn tm_sharpvox_voice(
        handle: *mut c_void,
        name: *const std::ffi::c_char,
        rate_scale: f32,
        pitch_scale: f32,
    ) -> i32;
    fn tm_sharpvox_speak(
        handle: *mut c_void,
        text: *const std::ffi::c_char,
        sink: extern "C" fn(*const i16, i32, *mut c_void),
        userdata: *mut c_void,
    ) -> i32;
}

/// The voices, by the names DECtalk gave them (which SharpVox knows too).
pub const VOICES: &[(&str, &str)] = &[
    ("paul", "Paul"),
    ("harry", "Harry"),
    ("frank", "Frank"),
    ("dennis", "Dennis"),
    ("betty", "Betty"),
    ("ursula", "Ursula"),
    ("wendy", "Wendy"),
    ("rita", "Rita"),
    ("kit", "Kit"),
    ("chris", "Chris"),
    ("pirate", "Pirate"),
];

pub struct SharpVox {
    handle: *mut c_void,
}

// One thread uses it at a time; nothing in it is tied to a thread.
unsafe impl Send for SharpVox {}

impl SharpVox {
    pub fn new() -> Result<Self> {
        // SAFETY: returns an owned handle or null.
        let handle = unsafe { tm_sharpvox_new() };
        if handle.is_null() {
            bail!("SharpVox could not start");
        }
        Ok(Self { handle })
    }

    pub fn sample_rate(&self) -> u32 {
        // SAFETY: the handle is valid until drop.
        unsafe { tm_sharpvox_sample_rate(self.handle) }.max(1) as u32
    }

    /// Chooses a voice; `speed` and `pitch` scale its own.
    pub fn set_voice(&mut self, name: &str, speed: f32, pitch: f32) -> Result<()> {
        let name = CString::new(name)?;
        // SAFETY: valid handle and string.
        if unsafe { tm_sharpvox_voice(self.handle, name.as_ptr(), speed, pitch) } == 0 {
            bail!("SharpVox has no voice called {}", name.to_string_lossy());
        }
        Ok(())
    }

    /// Says `text`, handing the sound to `sink` as it is made.
    pub fn speak(&mut self, text: &str, sink: &mut dyn FnMut(&[f32])) -> Result<()> {
        extern "C" fn forward(samples: *const i16, count: i32, userdata: *mut c_void) {
            if samples.is_null() || count <= 0 {
                return;
            }
            // SAFETY: `userdata` is the sink below, alive for the call, and
            // SharpVox hands `count` valid samples.
            let sink = unsafe { &mut *(userdata as *mut &mut dyn FnMut(&[f32])) };
            let samples = unsafe { std::slice::from_raw_parts(samples, count as usize) };
            let converted: Vec<f32> = samples.iter().map(|s| f32::from(*s) / 32_768.0).collect();
            sink(&converted);
        }
        // Inline commands ([:name paul] and the like) are SharpVox's own and
        // fine to keep; a NUL would cut the text short.
        let text = CString::new(text.replace('\0', " "))?;
        let mut sink: &mut dyn FnMut(&[f32]) = sink;
        let userdata = &mut sink as *mut &mut dyn FnMut(&[f32]) as *mut c_void;
        // SAFETY: valid handle and string; `userdata` outlives the call.
        if unsafe { tm_sharpvox_speak(self.handle, text.as_ptr(), forward, userdata) } == 0 {
            bail!("SharpVox could not say that");
        }
        Ok(())
    }
}

impl Drop for SharpVox {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and freed once.
        unsafe { tm_sharpvox_free(self.handle) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_voice_speaks() {
        let mut voice = SharpVox::new().unwrap();
        let rate = voice.sample_rate();
        assert!((8_000..=48_000).contains(&rate), "{rate}");
        let mut lengths = Vec::new();
        for (id, _) in VOICES {
            voice.set_voice(id, 1.0, 1.0).unwrap();
            let mut samples = Vec::new();
            voice
                .speak("Hello there, how are you?", &mut |s| {
                    samples.extend_from_slice(s)
                })
                .unwrap();
            let seconds = samples.len() as f32 / rate as f32;
            let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
            assert!((0.8..4.0).contains(&seconds), "{id}: {seconds} s");
            assert!(peak > 0.05, "{id}: peak {peak}");
            lengths.push(samples.len());
        }
        // Faster is shorter.
        voice.set_voice("paul", 1.5, 1.0).unwrap();
        let mut fast = 0;
        voice
            .speak("Hello there, how are you?", &mut |s| fast += s.len())
            .unwrap();
        assert!(fast < lengths[0] * 9 / 10, "{fast} vs {}", lengths[0]);
        assert!(voice.set_voice("nobody", 1.0, 1.0).is_err());
    }
}
