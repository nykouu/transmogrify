//! Which microphone to listen to.
//!
//! The session manager could decide this, but it does so once, when the app
//! starts, perhaps before the microphone is there; it may remember another
//! device for the app; and if the virtual microphone is the system's default
//! input, it must look for something else and can pick the wrong one. So the
//! engine keeps track of the devices itself and asks for one by name.

/// An input device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// PipeWire's number for it.
    pub id: u32,
    pub name: String,
    pub description: String,
    /// The session manager's order of preference.
    pub priority: i64,
}

/// The microphone the user chose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    pub name: Option<String>,
    /// Finds it again when its name changed, as after moving it to another
    /// USB port.
    pub description: Option<String>,
}

/// What is known about the system's devices. The virtual microphone is not
/// one of `sources`.
#[derive(Debug, Default)]
pub struct Devices {
    pub sources: Vec<Source>,
    /// Name of the system's default input.
    pub default: Option<String>,
}

impl Devices {
    /// The device to use now. Without a choice, or while the chosen one is
    /// missing, that is the system default, or if that is our own, the one
    /// the system likes best.
    pub fn choose(&self, wanted: &Wanted) -> Option<&Source> {
        let by_name = |name: &Option<String>| {
            let name = name.as_ref()?;
            self.sources.iter().find(|source| source.name == *name)
        };
        let by_description = || {
            wanted.name.as_ref()?;
            let description = wanted.description.as_ref()?;
            let mut same = self
                .sources
                .iter()
                .filter(|source| source.description == *description);
            // Two of the same kind cannot be told apart.
            same.next().filter(|_| same.next().is_none())
        };
        by_name(&wanted.name)
            .or_else(by_description)
            .or_else(|| by_name(&self.default))
            .or_else(|| {
                self.sources
                    .iter()
                    .max_by_key(|source| (source.priority, std::cmp::Reverse(source.id)))
            })
    }

    /// Reads a property of the system's "default" metadata.
    pub fn set_default(&mut self, value: Option<&str>) {
        self.default = value.and_then(|value| {
            let value: serde_json::Value = serde_json::from_str(value).ok()?;
            Some(value.get("name")?.as_str()?.to_string())
        });
    }
}

/// Decides when to connect the microphone again. Called a few times a second.
#[derive(Debug)]
pub struct Watch {
    quiet: f32,
    patience: f32,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            quiet: 0.0,
            patience: Self::PATIENCE,
        }
    }
}

impl Watch {
    /// A connected microphone always sends something, even if only silence.
    const PATIENCE: f32 = 2.0;
    const MAX_PATIENCE: f32 = 30.0;

    /// `seconds` passed. Returns true if the connection is dead: it failed,
    /// or brought nothing for too long. Waits longer each time in a row.
    pub fn dead(&mut self, seconds: f32, flowing: bool, failed: bool) -> bool {
        if flowing {
            *self = Self::default();
            return false;
        }
        self.quiet += seconds;
        let limit = if failed {
            self.patience / 4.0
        } else {
            self.patience
        };
        if self.quiet < limit {
            return false;
        }
        self.quiet = 0.0;
        self.patience = (self.patience * 2.0).min(Self::MAX_PATIENCE);
        true
    }
}

/// Notices a microphone that only ever sends perfect silence. Some start
/// that way and work once they are opened again. After the first sound this
/// stays out of the way: muted microphones and noise gates are silent too.
#[derive(Debug, Default)]
pub struct Wake {
    silent: f32,
    tries: u32,
}

impl Wake {
    /// Long enough for the system to close a device nobody uses.
    const REOPEN_SECS: f32 = 6.0;

    /// `seconds` passed, with or without any sound so far. Returns how long
    /// to disconnect, if that is worth a try.
    pub fn nudge(&mut self, seconds: f32, heard: bool) -> Option<f32> {
        if heard {
            self.silent = 0.0;
            return None;
        }
        self.silent += seconds;
        if self.silent < 3.0 || self.tries >= 2 {
            return None;
        }
        self.silent = 0.0;
        self.tries += 1;
        Some(if self.tries == 1 {
            0.0
        } else {
            Self::REOPEN_SECS
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: u32, name: &str, priority: i64) -> Source {
        Source {
            id,
            name: name.into(),
            description: format!("The {name}"),
            priority,
        }
    }

    fn wanted(name: &str) -> Wanted {
        Wanted {
            name: Some(name.into()),
            description: Some(format!("The {name}")),
        }
    }

    #[test]
    fn finds_the_right_microphone() {
        let mut devices = Devices::default();
        assert_eq!(devices.choose(&Wanted::default()), None);
        devices.sources = vec![source(1, "webcam", 1500), source(2, "headset", 2000)];
        let name = |devices: &Devices, wanted: &Wanted| {
            devices.choose(wanted).map(|source| source.name.clone())
        };
        // The virtual microphone as the default is not in the list.
        devices.set_default(Some(r#"{"name":"transmogrify_mic"}"#));
        assert_eq!(name(&devices, &Wanted::default()).unwrap(), "headset");
        devices.set_default(Some(r#"{"name":"webcam"}"#));
        assert_eq!(name(&devices, &Wanted::default()).unwrap(), "webcam");
        assert_eq!(name(&devices, &wanted("headset")).unwrap(), "headset");
        // Unplugged: the default until it is back.
        assert_eq!(name(&devices, &wanted("studio")).unwrap(), "webcam");
        // In another port.
        devices.sources[1].name = "headset.2".into();
        assert_eq!(name(&devices, &wanted("headset")).unwrap(), "headset.2");
        devices.set_default(Some("nonsense"));
        assert_eq!(devices.default, None);
    }

    #[test]
    fn a_silent_microphone_is_opened_again_twice() {
        let mut wake = Wake::default();
        let nudges: Vec<f32> = (0..400).filter_map(|_| wake.nudge(0.25, false)).collect();
        assert_eq!(nudges, [0.0, Wake::REOPEN_SECS]);
        let mut wake = Wake::default();
        assert!((0..400).all(|i| wake.nudge(0.25, i > 8).is_none()));
    }

    #[test]
    fn a_dead_connection_is_tried_again_with_patience() {
        let mut watch = Watch::default();
        let tries = |watch: &mut Watch, seconds: usize, failed: bool| {
            (0..seconds * 4)
                .filter(|_| watch.dead(0.25, false, failed))
                .count()
        };
        assert_eq!(tries(&mut watch, 1, false), 0);
        assert_eq!(tries(&mut watch, 1, false), 1);
        assert_eq!(tries(&mut watch, 4, false), 1);
        assert!(tries(&mut watch, 600, false) < 25);
        assert!(!watch.dead(0.25, true, false));
        assert_eq!(tries(&mut watch, 1, true), 1);
    }
}
