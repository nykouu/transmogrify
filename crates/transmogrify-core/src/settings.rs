//! User settings, stored as `$XDG_CONFIG_HOME/transmogrify/settings.toml`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// PipeWire node name of the microphone to use; `None` follows the
    /// system default.
    pub input_device: Option<String>,
    /// What it is called, to find it again when its node name changes.
    pub input_device_name: Option<String>,
    /// From before the processing chain existed; only read, see
    /// [`crate::chain::ChainConfig::load`].
    #[serde(skip_serializing)]
    pub noise_suppression: Option<crate::denoise::NoiseSuppression>,
    /// Seconds of silence after speech before the voice answers.
    pub pause: f32,
    /// If the transformed voice fails while live, switch to the real voice
    /// instead of going silent.
    pub fall_back_to_microphone: bool,
    /// The first-run tour was shown.
    pub tour_done: bool,
    /// Trade a little voice quality for speed.
    pub light_mode: bool,
    /// The microphone is only on while the push-to-talk key is held.
    pub push_to_talk: bool,
    /// Show an icon in the system tray.
    pub tray: bool,
    /// Start without showing the window when started at login.
    pub start_hidden: bool,
    /// Tell with a notification when the voice changes or the microphone is
    /// muted while the window is closed.
    pub notifications: bool,
    /// Voices last used, newest first, as [`crate::presets::ActiveVoice::key`]
    /// has them.
    pub recent_voices: Vec<String>,
    /// The filter profile of the voices that are not presets (no voice and
    /// the default one), by their key; see [`crate::filter_profiles`].
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub voice_filters: std::collections::BTreeMap<String, String>,
    /// Ids of the actions the user was offered keys for.
    pub shortcuts: Vec<String>,
    /// OSC control and the VRChat profile.
    pub osc: crate::osc::OscSettings,
    /// Lines to speak with one click or key.
    #[serde(rename = "phrase")]
    pub phrases: Vec<Phrase>,
    /// Names, game terms and other words speech recognition should listen
    /// for, written as they should be.
    pub words: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Phrase {
    /// Stays the same when others are removed.
    pub id: u32,
    pub text: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            input_device: None,
            input_device_name: None,
            noise_suppression: None,
            pause: crate::stt::DEFAULT_PAUSE_SECS,
            fall_back_to_microphone: false,
            tour_done: false,
            light_mode: false,
            push_to_talk: false,
            tray: false,
            start_hidden: true,
            notifications: true,
            recent_voices: Vec::new(),
            voice_filters: Default::default(),
            shortcuts: Vec::new(),
            osc: Default::default(),
            phrases: Vec::new(),
            words: Vec::new(),
        }
    }
}

impl Settings {
    pub(crate) fn path() -> PathBuf {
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

    /// Keeps `text` as a quick phrase, unless it is empty or already kept.
    pub fn add_phrase(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() || self.phrases.iter().any(|phrase| phrase.text == text) {
            return;
        }
        let last = self.phrases.iter().map(|phrase| phrase.id).max();
        self.phrases.push(Phrase {
            id: last.unwrap_or(0) + 1,
            text: text.to_string(),
        });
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
    fn words_are_kept_beside_phrases() {
        let settings = Settings {
            phrases: vec![Phrase {
                id: 1,
                text: "Hello.".into(),
            }],
            words: vec!["Kousei".into(), "Mann Co".into()],
            ..Settings::default()
        };
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }

    #[test]
    fn unknown_and_missing_keys_are_tolerated() {
        let settings: Settings =
            toml::from_str("fall_back_to_microphone = true\nfuture_key = 1\n").unwrap();
        assert!(settings.fall_back_to_microphone);
        assert_eq!(settings.input_device, None);
        assert_eq!(settings.noise_suppression, None);
        assert_eq!(settings.pause, crate::stt::DEFAULT_PAUSE_SECS);
        let mut settings = settings;
        settings.add_phrase(" Hello there ");
        settings.add_phrase("Hello there");
        settings.add_phrase(" ");
        settings.shortcuts.push("mute".into());
        assert_eq!(settings.phrases.len(), 1);
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }
}
