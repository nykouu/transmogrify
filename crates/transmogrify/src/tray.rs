//! The icon in the system tray (StatusNotifierItem, which most desktops and
//! bars show; GNOME needs an extension).

use std::sync::mpsc;

use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::MenuItem;

use crate::i18n::tr;

/// What was clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    ToggleVoice,
    ToggleMute,
    Quit,
}

/// What the icon and its menu show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    pub muted: bool,
    pub voice: bool,
    /// There is a transformed voice to switch to.
    pub can_switch: bool,
    pub voice_name: String,
}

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
        let item = |label: String, command| -> MenuItem<Self> {
            StandardItem {
                label,
                activate: Box::new(move |icon: &mut Self| icon.send(command)),
                ..Default::default()
            }
            .into()
        };
        let check = |label: String, checked, enabled, command| -> MenuItem<Self> {
            CheckmarkItem {
                label,
                checked,
                enabled,
                activate: Box::new(move |icon: &mut Self| icon.send(command)),
                ..Default::default()
            }
            .into()
        };
        vec![
            item(tr("Open Transmogrify"), TrayCommand::ShowWindow),
            MenuItem::Separator,
            check(
                tr("Transformed Voice"),
                self.state.voice,
                self.state.can_switch,
                TrayCommand::ToggleVoice,
            ),
            check(tr("Mute"), self.state.muted, true, TrayCommand::ToggleMute),
            MenuItem::Separator,
            item(tr("Quit"), TrayCommand::Quit),
        ]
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
