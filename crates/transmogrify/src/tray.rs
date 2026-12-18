//! The icon in the system tray (StatusNotifierItem, which most desktops and
//! bars show; GNOME needs an extension).

use std::sync::mpsc;

use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::MenuItem;

use crate::i18n::tr;

/// What was clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    /// Switch to a voice, by its key.
    Voice(String),
    ToggleVoice,
    ToggleMute,
    ToggleMonitoring,
    Quit,
}

/// What the icon and its menu show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    pub muted: bool,
    /// The user hears what others hear.
    pub monitoring: bool,
    pub voice: bool,
    /// There is a transformed voice to switch to.
    pub can_switch: bool,
    pub voice_name: String,
    /// Voices last used: key, name, and whether it is the active one.
    pub recent: Vec<(String, String, bool)>,
}

/// Voices the menu offers.
pub const RECENT: usize = 5;

struct Icon {
    state: TrayState,
    commands: mpsc::Sender<TrayCommand>,
}

impl Icon {
    fn send(&self, command: TrayCommand) {
        let _ = self.commands.send(command);
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        transmogrify_core::APP_ID.into()
    }
    fn title(&self) -> String {
        tr("Transmogrify")
    }
    fn icon_name(&self) -> String {
        if self.state.muted {
            "microphone-disabled-symbolic".into()
        } else {
            "audio-input-microphone-symbolic".into()
        }
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: tr("Transmogrify"),
            description: if self.state.muted {
                tr("Muted")
            } else if self.state.voice {
                self.state.voice_name.clone()
            } else {
                tr("Real voice")
            },
            ..Default::default()
        }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::ShowWindow);
    }
    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::ToggleMute);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: String, command: TrayCommand| -> MenuItem<Self> {
            StandardItem {
                label,
                activate: Box::new(move |icon: &mut Self| icon.send(command.clone())),
                ..Default::default()
            }
            .into()
        };
        let check = |label: String, checked, enabled, command: TrayCommand| -> MenuItem<Self> {
            CheckmarkItem {
                label,
                checked,
                enabled,
                activate: Box::new(move |icon: &mut Self| icon.send(command.clone())),
                ..Default::default()
            }
            .into()
        };
        let mut voices: Vec<MenuItem<Self>> = self
            .state
            .recent
            .iter()
            .map(|(key, name, active)| {
                // Underscores would mark access keys.
                let name = name.replace('_', "__");
                check(name, *active, true, TrayCommand::Voice(key.clone()))
            })
            .collect();
        if !voices.is_empty() {
            voices.insert(0, MenuItem::Separator);
        }
        let mut menu = vec![
            item(tr("Open Transmogrify"), TrayCommand::ShowWindow),
            MenuItem::Separator,
            check(
                tr("Transformed Voice"),
                self.state.voice,
                self.state.can_switch,
                TrayCommand::ToggleVoice,
            ),
            check(tr("Mute"), self.state.muted, true, TrayCommand::ToggleMute),
            check(
                tr("Monitor Output"),
                self.state.monitoring,
                true,
                TrayCommand::ToggleMonitoring,
            ),
        ];
        menu.extend(voices);
        menu.extend([MenuItem::Separator, item(tr("Quit"), TrayCommand::Quit)]);
        menu
    }
}

/// The icon; it disappears when this is dropped.
pub struct Tray {
    handle: Handle<Icon>,
    commands: mpsc::Receiver<TrayCommand>,
    shown: TrayState,
}

impl Tray {
    pub fn new(state: TrayState) -> Result<Self, ksni::Error> {
        let (sender, commands) = mpsc::channel();
        let icon = Icon {
            state: state.clone(),
            commands: sender,
        };
        // At login the bar may start later than this app; the icon appears
        // once there is a place for it.
        let handle = icon
            .assume_sni_available(true)
            // A Flatpak may not take the name such icons usually have.
            .disable_dbus_name(crate::autostart::in_flatpak())
            .spawn()?;
        Ok(Self {
            handle,
            commands,
            shown: state,
        })
    }

    pub fn update(&mut self, state: TrayState) {
        if state != self.shown {
            self.shown = state.clone();
            self.handle.update(|icon| icon.state = state);
        }
    }

    pub fn poll(&self) -> Option<TrayCommand> {
        self.commands.try_recv().ok()
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}
