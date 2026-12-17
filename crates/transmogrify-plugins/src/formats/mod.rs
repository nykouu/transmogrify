//! The plugin formats. Each turns its own interface into an [`Instance`].

mod clap;
mod lv2;
mod vst2;
mod vst3;

use std::cell::UnsafeCell;
use std::ffi::{c_char, CStr};
use std::sync::Arc;

use anyhow::Result;

use crate::{Format, PluginInfo, PluginRef, MAX_BLOCK};

/// What happened since the last look.
#[derive(Debug, Default)]
pub struct Idle {
    /// Values changed by the plugin itself (from its own window).
    pub changed: Vec<(u32, f64)>,
    /// Something worth saving changed.
    pub dirty: bool,
    /// The plugin wants its window this large.
    pub resize: Option<(u32, u32)>,
    /// The plugin closed its interface.
    pub closed: bool,
}

/// A loaded plugin. [`Self::process`] is called from the audio thread, all
/// else from the main thread.
pub trait Instance: Send + Sync {
    fn info(&self) -> PluginInfo;
    /// Processes mono audio in place, at most [`MAX_BLOCK`] samples.
    fn process(&self, samples: &mut [f32], changes: &[(u32, f64)]);
    /// Tells the plugin's interface about a change that also reaches
    /// [`Self::process`].
    fn set_param(&self, _id: u32, _value: f64) {}
    /// A value as the plugin writes it.
    fn text(&self, id: u32, value: f64) -> String;
    fn save(&self) -> Option<Vec<u8>>;
    fn load(&self, state: &[u8]);
    /// Draws the plugin's interface into an X11 window; returns its size.
    fn open_editor(&self, _parent: u32) -> Result<(u32, u32)> {
        anyhow::bail!("this plugin has no window")
    }
    fn close_editor(&self) {}
    fn idle(&self) -> Idle {
        Idle::default()
    }
}

pub fn load(plugin: &PluginRef) -> Result<Arc<dyn Instance>> {
    Ok(match plugin.format {
        Format::Clap => Arc::new(clap::Clap::load(plugin)?),
        Format::Lv2 => Arc::new(lv2::Lv2::load(plugin)?),
        Format::Vst3 => Arc::new(vst3::Vst3::load(plugin)?),
        Format::Vst2 => Arc::new(vst2::Vst2::load(plugin)?),
    })
}

/// The effects in a plugin file (for LV2: all that are installed).
pub fn describe(format: Format, path: &str) -> Result<Vec<PluginRef>> {
    match format {
        Format::Clap => clap::describe(path),
        Format::Lv2 => lv2::describe(),
        Format::Vst3 => vst3::describe(path),
        Format::Vst2 => vst2::describe(path),
    }
}

/// State used by one thread only, inside an [`Instance`] shared by two.
struct ThreadOnly<T>(UnsafeCell<T>);

// SAFETY: every use names the one thread that touches the value.
unsafe impl<T> Sync for ThreadOnly<T> {}
unsafe impl<T> Send for ThreadOnly<T> {}

impl<T> ThreadOnly<T> {
    fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// # Safety
    /// Only the owning thread may call this, one borrow at a time.
    #[allow(clippy::mut_from_ref)]
    unsafe fn get(&self) -> &mut T {
        &mut *self.0.get()
    }
}

/// Audio buffers for one group of channels.
struct Channels {
    data: Vec<Vec<f32>>,
    pointers: Vec<*mut f32>,
}

impl Channels {
    fn new(count: usize) -> Self {
        let mut data = vec![vec![0.0; MAX_BLOCK]; count];
        let pointers = data.iter_mut().map(|c| c.as_mut_ptr()).collect();
        Self { data, pointers }
    }

    fn fill(&mut self, samples: &[f32]) {
        for channel in &mut self.data {
            channel[..samples.len()].copy_from_slice(samples);
        }
    }

    fn clear(&mut self) {
        for channel in &mut self.data {
            channel.fill(0.0);
        }
    }

    /// Stereo becomes mono again; further channels are extras.
    fn mix_into(&self, samples: &mut [f32]) {
        match self.data.as_slice() {
            [] => {}
            [one] => samples.copy_from_slice(&one[..samples.len()]),
            [left, right, ..] => {
                for (i, sample) in samples.iter_mut().enumerate() {
                    *sample = (left[i] + right[i]) * 0.5;
                }
            }
        }
    }
}

/// Text from a C string that may be null.
unsafe fn text(pointer: *const c_char) -> String {
    if pointer.is_null() {
        String::new()
    } else {
        CStr::from_ptr(pointer).to_string_lossy().trim().to_string()
    }
}

/// Text from a fixed-size C buffer that may lack the final zero.
fn buffer_text(buffer: &[c_char]) -> String {
    let bytes: Vec<u8> = buffer
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

/// Waits up to no time for the descriptors; returns what is ready on each.
fn poll(descriptors: &[(i32, i16)]) -> Vec<(i32, i16)> {
    let mut list: Vec<libc::pollfd> = descriptors
        .iter()
        .map(|&(fd, events)| libc::pollfd {
            fd,
            events,
            revents: 0,
        })
        .collect();
    if list.is_empty() {
        return Vec::new();
    }
    // SAFETY: the list is valid for its length.
    unsafe { libc::poll(list.as_mut_ptr(), list.len() as libc::nfds_t, 0) };
    list.into_iter()
        .filter(|entry| entry.revents != 0)
        .map(|entry| (entry.fd, entry.revents))
        .collect()
}
