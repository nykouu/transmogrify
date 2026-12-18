//! Controlling the running app from the command line, so that any desktop
//! can tie a key to `transmogrify --mute`.

use gtk::{gio, glib};
use transmogrify_core::osc::OscCommand;
use transmogrify_core::APP_ID;

use gio::prelude::*;

/// The app action that takes a command, see [`OscCommand::from_text`].
pub const ACTION: &str = "control";

const HELP: &str = "\
Usage: transmogrify [FILE.voicepreset...]
       transmogrify OPTION

These control the copy that is already running:
  --toggle-voice           Switch between your real and the transformed voice
  --mute [on|off]          Mute, unmute or (with neither) toggle
  --preset NAME|NUMBER     Switch voice (0 = None, 1 = Default Voice,
                           2 = first preset)
  --sound NAME|NUMBER      Play a sound (1 = first sound)
  --stop-sounds            Stop all sounds
  --music [on|off]         Play or pause the background music
  --talk [on|off]          With push-to-talk: open (on) or shut (off) the
                           microphone; neither toggles
  --say TEXT               Speak the text with the transformed voice
  --phrase NUMBER          Speak a quick phrase (1 = first phrase)

Other options:
  --list-plugins           List the plugins that can be used as filters
  --version                Show the version
  --help                   Show this help";

/// Handles a control option, if `args` (without the program name) is one.
pub fn run(args: &[String]) -> Option<glib::ExitCode> {
    let (option, value) = (args.first()?.as_str(), args.get(1).map(String::as_str));
    if matches!(option, "--help" | "-h") {
        println!("{HELP}");
        return Some(glib::ExitCode::SUCCESS);
    }
    let text = match (option, value) {
        ("--toggle-voice", None) => "voice".to_string(),
        ("--stop-sounds", None) => "stop-sounds".to_string(),
        ("--mute" | "--music" | "--talk", None) => option[2..].to_string(),
        (
            "--mute" | "--music" | "--talk" | "--preset" | "--sound" | "--say" | "--phrase",
            Some(value),
        ) if args.len() == 2 => {
            format!("{}/{value}", &option[2..])
        }
        (
            "--toggle-voice" | "--stop-sounds" | "--mute" | "--music" | "--talk" | "--preset"
            | "--sound" | "--say" | "--phrase",
            _,
        ) => String::new(),
        _ => return None,
    };
    if OscCommand::from_text(&text).is_none() {
        eprintln!("transmogrify: that is not how {option} is used; see --help");
        return Some(glib::ExitCode::FAILURE);
    }
    Some(match send(&text) {
        Ok(()) => glib::ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("transmogrify: not running");
            glib::ExitCode::FAILURE
        }
    })
}

fn send(command: &str) -> Result<(), glib::Error> {
    let app = gio::Application::new(Some(APP_ID), gio::ApplicationFlags::IS_LAUNCHER);
    app.register(gio::Cancellable::NONE)?;
    if !app.is_remote() {
        // There is no session bus to find the other copy on.
        return Err(glib::Error::new(gio::IOErrorEnum::NotConnected, "no bus"));
    }
    app.activate_action(ACTION, Some(&command.to_variant()));
    if let Some(connection) = app.dbus_connection() {
        connection.flush_sync(gio::Cancellable::NONE)?;
    }
    Ok(())
}
