//! User settings, stored as `$XDG_CONFIG_HOME/transmogrify/settings.toml`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// PipeWire node name of the microphone to use; `None` follows the
    /// system default.
    pub input_device: Option<String>,
    /// If the transformed voice fails while live, switch to the real voice
    /// instead of going silent.
    pub fall_back_to_microphone: bool,
    /// The first-run tour was shown.
    pub tour_done: bool,
    /// Trade a little voice quality for speed.
    pub light_mode: bool,
    /// OSC control and the VRChat profile.
    pub osc: crate::osc::OscSettings,
}

impl Settings {
    fn path() -> PathBuf {
        if let Some(path) = std::env::var_os("TRANSMOGRIFY_SETTINGS").filter(|v| !v.is_empty()) {
            return PathBuf::from(path);
        }
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        config_home.join("transmogrify").join("settings.toml")
    }

    /// Loads the settings; a missing or unreadable file gives the defaults.
    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                log::warn!("ignoring {}: {err}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        let result = toml::to_string_pretty(self)
            .map_err(std::io::Error::other)
            .and_then(|text| {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, text)
            });
        if let Err(err) = result {
            log::warn!("could not save settings to {}: {err}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_missing_keys_are_tolerated() {
        let settings: Settings =
            toml::from_str("fall_back_to_microphone = true\nfuture_key = 1\n").unwrap();
        assert!(settings.fall_back_to_microphone);
        assert_eq!(settings.input_device, None);
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }
}
