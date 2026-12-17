//! Transmogrify: speak in another voice.
//!
//! This is the libadwaita front end. Everything that touches audio lives in
//! `transmogrify-core`.

mod add_filter;
mod autostart;
mod downloads;
mod i18n;
mod new_voice;
mod preferences;
mod presets_view;
mod processing_view;
mod tour;
mod tray;
mod window;

use adw::prelude::*;
use gtk::{gio, glib};
use transmogrify_core::APP_ID;

use crate::i18n::tr;

fn main() -> glib::ExitCode {
    // Plugins run in copies of this program; those go no further than this.
    transmogrify_plugins::run_if_requested();

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    i18n::init();
    glib::set_application_name(&tr("Transmogrify"));

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|app| {
        let quit = gio::ActionEntry::builder("quit")
            .activate(|app: &adw::Application, _, _| app.quit())
            .build();
        let about = gio::ActionEntry::builder("about")
            .activate(|app: &adw::Application, _, _| show_about(app))
            .build();
        app.add_action_entries([quit, about]);
        app.set_accels_for_action("app.quit", &["<Control>q"]);
        app.set_accels_for_action("win.toggle-mute", &["<Control>m"]);
        app.set_accels_for_action("win.toggle-voice", &["<Control>t"]);
        app.set_accels_for_action("win.new-voice", &["<Control>n"]);
        app.set_accels_for_action("win.preferences", &["<Control>comma"]);
    });

    // Closing the window keeps Transmogrify (and its virtual microphone)
    // running; launching it again brings the window back.
    app.connect_activate(|app| match app.active_window() {
        Some(window) => window.present(),
        None => {
            let (window, hidden) = window::build(app);
            // Started at login: stay out of the way if the user wants that.
            if !(hidden && started_at_login()) {
                window.present();
            }
        }
    });

    // Opening a .voicepreset file (from a file manager or the command
    // line) offers to add that voice.
    app.connect_open(|app, files, _| {
        app.activate();
        if let Some(window) = app.active_window() {
            for path in files.iter().filter_map(|file| file.path()) {
                let _ = WidgetExt::activate_action(
                    &window,
                    "win.import-file",
                    Some(&path.to_string_lossy().to_variant()),
                );
            }
        }
    });

    let args: Vec<String> = std::env::args()
        .filter(|arg| arg != autostart::BACKGROUND_ARGUMENT)
        .collect();
    app.run_with_args(&args)
}

fn started_at_login() -> bool {
    std::env::args().any(|arg| arg == autostart::BACKGROUND_ARGUMENT)
}

fn show_about(app: &adw::Application) {
    let about = adw::AboutDialog::builder()
        .application_name(tr("Transmogrify"))
        .application_icon(APP_ID)
        .developer_name("nykouu")
        .version(env!("CARGO_PKG_VERSION"))
        .comments(tr("Speak in another voice"))
        .license_type(gtk::License::Gpl30)
        .build();
    about.present(app.active_window().as_ref());
}
