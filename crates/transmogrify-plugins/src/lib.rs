//! Audio plugin hosting.
//!
//! Every plugin runs in a process of its own. A plugin that crashes or hangs
//! (Windows plugins bridged by yabridge do, now and then) is then skipped
//! instead of taking the microphone down with it.
//!
//! The host process is the same program started with [`HOST_ARGUMENT`]; its
//! `main` must call [`run_if_requested`] before anything else. The two talk
//! over pipes; see [`protocol`].

mod client;
mod editor;
mod formats;
mod host;
pub mod protocol;
mod scan;

use serde::{Deserialize, Serialize};

pub use client::{host_program, Control, Event, RemotePlugin};
pub use scan::{cached, scan, ScanProgress};

/// First argument that turns the program into a plugin host.
pub const HOST_ARGUMENT: &str = "--plugin-host";
/// First argument that makes the program describe one plugin file.
pub const SCAN_ARGUMENT: &str = "--plugin-scan";

/// Plugins process audio at this rate, in mono.
pub const SAMPLE_RATE: u32 = 48_000;
/// Longest block handed to a plugin.
pub const MAX_BLOCK: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Clap,
    Lv2,
    Vst3,
    Vst2,
}

impl Format {
    pub const ALL: [Self; 4] = [Self::Clap, Self::Lv2, Self::Vst3, Self::Vst2];

    pub fn label(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Lv2 => "LV2",
            Self::Vst3 => "VST3",
            Self::Vst2 => "VST",
        }
    }
}

/// Identifies an installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRef {
    pub format: Format,
    /// The plugin's file or bundle; empty for LV2.
    #[serde(default)]
    pub path: String,
    /// Which plugin in the file (or the LV2 URI). Empty means the first.
    #[serde(default)]
    pub uid: String,
    pub name: String,
    #[serde(default)]
    pub vendor: String,
}

impl PluginRef {
    /// True for a Windows plugin bridged by yabridge.
    pub fn is_bridged(&self) -> bool {
        self.path.contains("yabridge")
    }
}

/// One setting of a loaded plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub id: u32,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    /// 0 for a continuous range, otherwise the number of steps in it; 1
    /// means on or off.
    pub steps: u32,
    /// The value as the plugin writes it ("-12.0 dB").
    pub text: String,
}

/// What a plugin says about itself once loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub name: String,
    pub has_editor: bool,
    pub params: Vec<Param>,
}

/// Runs the plugin host or scanner if the program was started as one, and
/// does not return in that case.
pub fn run_if_requested() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some(HOST_ARGUMENT) => host::run(),
        Some(SCAN_ARGUMENT) => scan::describe(args.next(), args.next()),
        _ => {}
    }
}
