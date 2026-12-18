//! Keys that work while another app has the focus, through the desktop's
//! global shortcuts portal. The desktop owns the keys: it asks the user for
//! them and remembers them. Desktops without the portal can run the same
//! things as commands, see [`crate::control`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gio::prelude::*;
use gtk::glib::variant::ObjectPath;
use gtk::{gio, glib};
use transmogrify_core::osc::OscCommand;
use transmogrify_core::APP_ID;

use crate::autostart::in_flatpak;
use crate::i18n::tr;
use crate::window::{run_command, State};

const BUS: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
/// The push-to-talk action, which works while its key is held.
pub const TALK: &str = "talk";

/// Something a key can do.
pub struct Action {
    /// What [`OscCommand::from_text`] understands; also what the desktop
    /// remembers the key by.
    pub id: String,
    pub title: String,
    /// Arguments that do the same from a terminal.
    arguments: Vec<String>,
}

impl Action {
    /// The command to tie to a key by hand.
    pub fn command(&self) -> String {
        let program = if in_flatpak() {
            format!("flatpak run {APP_ID}")
        } else {
            match std::env::var("APPIMAGE") {
                Ok(image) => quote(&image),
                Err(_) => "transmogrify".to_string(),
            }
        };
        let arguments = self.arguments.iter().map(|argument| quote(argument));
        std::iter::once(program)
            .chain(arguments)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Quotes an argument for a shell if it needs that.
fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// Everything a key can do at the moment.
pub fn actions(state: &State) -> Vec<Action> {
    let action = |id: String, title: String, arguments: &[&str]| Action {
        id,
        title,
        arguments: arguments.iter().map(ToString::to_string).collect(),
    };
    let voice = |id: &str, name: &str| {
        action(
            format!("preset/{id}"),
            // Translators: {} is the name of a voice.
            tr("Voice: {}").replace("{}", name),
            &["--preset", id],
        )
    };
    let mut list = vec![
        action("mute".into(), tr("Mute"), &["--mute"]),
        action(TALK.into(), tr("Push to Talk (Hold)"), &["--talk"]),
        action(
            "voice".into(),
            tr("Real or Transformed Voice"),
            &["--toggle-voice"],
        ),
        action(
            "music".into(),
            tr("Play or Pause Background Music"),
            &["--music"],
        ),
        action(
            "stop-sounds".into(),
            tr("Stop All Sounds"),
            &["--stop-sounds"],
        ),
        voice("none", &tr("None")),
        voice("default", &tr("Default Voice")),
    ];
    for preset in state.presets.borrow().iter() {
        list.push(voice(&preset.id, &preset.name));
    }
    for sound in &state.sounds.borrow().sounds {
        list.push(action(
            format!("sound-id/{}", sound.id),
            // Translators: {} is the name of a sound.
            tr("Sound: {}").replace("{}", &sound.name),
            &["--sound", &sound.name],
        ));
    }
    for phrase in &state.settings.borrow().phrases {
        list.push(action(
            format!("phrase-id/{}", phrase.id),
            // Translators: {} is a sentence the user saved.
            tr("Say: {}").replace("{}", &phrase.text),
            &["--say", &phrase.text],
        ));
    }
    list
}

type Listening = Rc<RefCell<Option<gio::SignalSubscription>>>;

/// The connection to the portal.
#[derive(Default)]
pub struct Shortcuts {
    connection: RefCell<Option<gio::DBusConnection>>,
    /// Version of the portal; 0 if there is none.
    version: Cell<u32>,
    session: RefCell<Option<ObjectPath>>,
    /// What each action's key is called, by id.
    keys: RefCell<HashMap<String, String>>,
    subscriptions: RefCell<Vec<gio::SignalSubscription>>,
    requests: Cell<u32>,
    /// Questions the desktop has not answered yet.
    pending: RefCell<Vec<Listening>>,
    changed: RefCell<Option<Box<dyn Fn()>>>,
}

impl Shortcuts {
    pub fn available(&self) -> bool {
        self.version.get() > 0
    }

    pub fn key(&self, id: &str) -> Option<String> {
        self.keys.borrow().get(id).cloned()
    }

    /// Calls `changed` whenever keys change; replaces the last one.
    pub fn connect_changed(&self, changed: Option<Box<dyn Fn()>>) {
        self.changed.replace(changed);
    }

    fn waiting(&self, listening: Listening) {
        let mut pending = self.pending.borrow_mut();
        pending.retain(|other| other.borrow().is_some());
        if listening.borrow().is_some() {
            pending.push(listening);
        }
    }

    fn set_keys(&self, shortcuts: &glib::Variant) {
        let mut keys = HashMap::new();
        for (id, details) in shortcuts
            .get::<Vec<(String, glib::VariantDict)>>()
            .unwrap_or_default()
        {
            if let Ok(Some(key)) = details.lookup::<String>("trigger_description") {
                if !key.is_empty() {
                    keys.insert(id, key);
                }
            }
        }
        self.keys.replace(keys);
        if let Some(changed) = self.changed.borrow().as_ref() {
            changed();
        }
    }
}

/// Finds the portal and takes the keys chosen earlier into use.
pub fn connect(state: &Rc<State>) {
    let connection = match open() {
        Ok(connection) => connection,
        Err(err) => {
            log::info!("no global shortcuts: {err}");
            return;
        }
    };
    let subscribe = |member: &str, callback: fn(&State, &glib::Variant)| {
        let state = Rc::downgrade(state);
        connection.subscribe_to_signal(
            Some(BUS),
            Some(INTERFACE),
            Some(member),
            Some(PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let Some(state) = state.upgrade() {
                    callback(&state, signal.parameters);
                }
            },
        )
    };
    let subscriptions = vec![
        subscribe("Activated", |state, parameters| {
            let id = parameters.child_value(1).get::<String>();
            let command = match id.as_deref() {
                // Held, not toggled.
                Some(TALK) => Some(OscCommand::Talk(Some(true))),
                Some(id) => OscCommand::from_text(id),
                None => None,
            };
            if let Some(command) = command {
                run_command(state, command);
            }
        }),
        subscribe("Deactivated", |state, parameters| {
            if parameters.child_value(1).get::<String>().as_deref() == Some(TALK) {
                run_command(state, OscCommand::Talk(Some(false)));
            }
        }),
        subscribe("ShortcutsChanged", |state, parameters| {
            state.shortcuts.set_keys(&parameters.child_value(1));
        }),
    ];
    state.shortcuts.subscriptions.replace(subscriptions);
    state.shortcuts.connection.replace(Some(connection.clone()));

    let state = Rc::downgrade(state);
    connection.call(
        Some(BUS),
        PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(INTERFACE, "version").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        move |reply| {
            let Some(state) = state.upgrade() else {
                return;
            };
            let version = reply
                .ok()
                .and_then(|reply| reply.child_value(0).as_variant())
                .and_then(|version| version.get::<u32>())
                .unwrap_or(0);
            state.shortcuts.version.set(version);
            let chosen = state.settings.borrow().shortcuts.clone();
            if version > 0 && !chosen.is_empty() {
                // Only what the user saw before, so that no dialog opens now.
                bind(&state, move |id| chosen.iter().any(|known| known == id));
            }
        },
    );
}

/// A connection of its own: the portal must learn the app's name before
/// anything else is asked of it.
fn open() -> Result<gio::DBusConnection, glib::Error> {
    let address =
        gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let connection = gio::DBusConnection::for_address_sync(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )?;
    connection.set_exit_on_close(false);
    if !in_flatpak() {
        connection.call(
            Some(BUS),
            PATH,
            "org.freedesktop.host.portal.Registry",
            "Register",
            Some(&(APP_ID, glib::VariantDict::new(None)).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            // Older portals work the name out by themselves.
            |_| {},
        );
    }
    Ok(connection)
}

/// Lets the user choose keys for everything there is now, in the desktop's
/// own dialog.
pub fn choose(state: &Rc<State>) {
    let ids: Vec<String> = actions(state).into_iter().map(|a| a.id).collect();
    let known = {
        let settings = state.settings.borrow();
        ids.iter().all(|id| settings.shortcuts.contains(id))
    };
    let shortcuts = &state.shortcuts;
    let session = shortcuts.session.borrow().clone();
    if let (true, 2.., Some(session)) = (known, shortcuts.version.get(), session) {
        if let Some(connection) = shortcuts.connection.borrow().as_ref() {
            let options = glib::VariantDict::new(None);
            connection.call(
                Some(BUS),
                PATH,
                INTERFACE,
                "ConfigureShortcuts",
                Some(&(session, "", options).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                -1,
                gio::Cancellable::NONE,
                |reply| {
                    if let Err(err) = reply {
                        log::warn!("could not open the shortcut settings: {err}");
                    }
                },
            );
            return;
        }
    }
    bind(state, |_| true);
}

/// Asks the portal for the keys of the actions that `wanted` accepts. The
/// desktop opens its dialog if there are new ones.
fn bind(state: &Rc<State>, wanted: impl Fn(&str) -> bool + 'static) {
    // Keys can be bound once per session, so start over with a new one.
    if let Some(session) = state.shortcuts.session.take() {
        if let Some(connection) = state.shortcuts.connection.borrow().as_ref() {
            connection.call(
                Some(BUS),
                session.as_str(),
                "org.freedesktop.portal.Session",
                "Close",
                None,
                None,
                gio::DBusCallFlags::NONE,
                -1,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }
    let options = glib::VariantDict::new(None);
    options.insert("session_handle_token", new_token(state));
    request(
        state,
        "CreateSession",
        options,
        |options| glib::Variant::tuple_from_iter([options]),
        move |state, results| {
            // Some portals answer with a string, others with a path.
            let session = results
                .lookup_value("session_handle", None)
                .and_then(|handle| handle.str().map(str::to_string))
                .and_then(|path| ObjectPath::try_from(path).ok());
            let Some(session) = session else {
                log::warn!("the shortcuts portal gave no session");
                return;
            };
            state.shortcuts.session.replace(Some(session.clone()));
            let offered: Vec<Action> = actions(state)
                .into_iter()
                .filter(|action| wanted(&action.id))
                .collect();
            let list: Vec<(String, glib::VariantDict)> = offered
                .iter()
                .map(|action| {
                    let details = glib::VariantDict::new(None);
                    details.insert("description", action.title.as_str());
                    (action.id.clone(), details)
                })
                .collect();
            let ids: Vec<String> = offered.into_iter().map(|action| action.id).collect();
            request(
                state,
                "BindShortcuts",
                glib::VariantDict::new(None),
                move |options| {
                    glib::Variant::tuple_from_iter([
                        session.to_variant(),
                        list.to_variant(),
                        "".to_variant(),
                        options,
                    ])
                },
                move |state, results| {
                    state.settings.borrow_mut().shortcuts = ids;
                    state.settings.borrow().save();
                    if let Some(shortcuts) = results.lookup_value("shortcuts", None) {
                        state.shortcuts.set_keys(&shortcuts);
                    }
                },
            );
        },
    );
}

fn new_token(state: &State) -> String {
    let requests = &state.shortcuts.requests;
    requests.set(requests.get() + 1);
    format!("transmogrify{}", requests.get())
}

/// Calls a portal method and runs `done` with what it answers, which can
/// take as long as the user looks at a dialog. If the user cancels, `done`
/// does not run.
fn request(
    state: &Rc<State>,
    method: &'static str,
    options: glib::VariantDict,
    parameters: impl FnOnce(glib::Variant) -> glib::Variant,
    done: impl FnOnce(&Rc<State>, glib::VariantDict) + 'static,
) {
    let Some(connection) = state.shortcuts.connection.borrow().clone() else {
        return;
    };
    let Some(name) = connection.unique_name() else {
        return;
    };
    let token = new_token(state);
    options.insert("handle_token", token.as_str());
    let sender = name.trim_start_matches(':').replace('.', "_");
    let path = format!("{PATH}/request/{sender}/{token}");

    // Listens until the answer comes, or the call fails.
    let listening = Listening::default();
    let done = RefCell::new(Some(done));
    let subscription = connection.subscribe_to_signal(
        Some(BUS),
        Some("org.freedesktop.portal.Request"),
        Some("Response"),
        Some(&path),
        None,
        gio::DBusSignalFlags::NONE,
        {
            let state = Rc::downgrade(state);
            let listening = Rc::downgrade(&listening);
            move |signal| {
                let code = signal.parameters.child_value(0).get::<u32>();
                let results = glib::VariantDict::new(Some(&signal.parameters.child_value(1)));
                if let (Some(done), Some(state)) = (done.take(), state.upgrade()) {
                    match code {
                        Some(0) => done(&state, results),
                        _ => log::info!("{method}: cancelled"),
                    }
                }
                // Last, since this frees what the closure holds.
                if let Some(listening) = listening.upgrade() {
                    let subscription = listening.take();
                    glib::idle_add_local_once(move || drop(subscription));
                }
            }
        },
    );
    listening.replace(Some(subscription));
    connection.call(
        Some(BUS),
        PATH,
        INTERFACE,
        method,
        Some(&parameters(options.end())),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        {
            let state = Rc::downgrade(state);
            move |reply| match reply {
                // Keeps listening.
                Ok(_) => {
                    if let Some(state) = state.upgrade() {
                        state.shortcuts.waiting(listening);
                    }
                }
                Err(err) => {
                    listening.take();
                    log::warn!("{method}: {err}");
                    if let Some(state) = state.upgrade() {
                        state.toast(&tr("The desktop could not set the keys"));
                    }
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_survive_a_shell() {
        assert_eq!(quote("--mute"), "--mute");
        assert_eq!(quote("Air Horn"), "'Air Horn'");
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}
