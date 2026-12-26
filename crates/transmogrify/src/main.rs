//! Transmogrify: speak in another voice.
//!
//! This is the libadwaita front end. Everything that touches audio lives in
//! `transmogrify-core`.

mod add_filter;
mod autostart;
mod control;
mod downloads;
mod filter_profiles_ui;
mod i18n;
mod new_voice;
mod online_voice;
mod phrases;
mod pictures;
mod preferences;
mod presets_view;
mod processing_view;
mod shortcuts;
mod sounds_view;
mod tour;
mod translate_ui;
mod tray;
mod window;

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use gtk::{gio, glib};
use transmogrify_core::APP_ID;

use crate::i18n::tr;

/// Start the program again once this copy has quit.
static RESTART: AtomicBool = AtomicBool::new(false);

fn main() -> glib::ExitCode {
    transmogrify_core::memory::configure();
    // Plugins run in copies of this program; those go no further than this.
    transmogrify_plugins::run_if_requested();
    if let Some(code) = run_without_window() {
        return code;
    }

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,zbus=warn"))
        .init();
    // So does the voice on the graphics card.
    transmogrify_core::qwen_host::run_if_requested();
    transmogrify_core::rvc::host::run_if_requested();
    transmogrify_core::diffsinger::host::run_if_requested();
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
        let restart = gio::ActionEntry::builder("restart")
            .activate(|app: &adw::Application, _, _| {
                RESTART.store(true, Ordering::Relaxed);
                app.quit();
            })
            .build();
        let control = gio::ActionEntry::builder(control::ACTION)
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(|app: &adw::Application, _, command| {
                if let Some(window) = app.windows().first() {
                    let _ = WidgetExt::activate_action(window, "win.control", command);
                }
            })
            .build();
        app.add_action_entries([quit, about, restart, control]);
        app.set_accels_for_action("app.quit", &["<Control>q"]);
        app.set_accels_for_action("win.toggle-mute", &["<Control>m"]);
        app.set_accels_for_action("win.toggle-voice", &["<Control>t"]);
        app.set_accels_for_action("win.new-voice", &["<Control>n"]);
        app.set_accels_for_action("win.preferences", &["<Control>comma"]);
    });

    // Closing the window keeps Transmogrify (and its virtual microphone)
    // running; launching it again brings the window back.
    app.connect_activate(|app| match app.active_window() {
        Some(window) => {
            window.present();
            // It kept running while a newer version was put in its place.
            if replaced_program().is_some() {
                let _ = WidgetExt::activate_action(&window, "win.offer-restart", None);
            }
        }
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
    let code = app.run_with_args(&args);
    if RESTART.load(Ordering::Relaxed) {
        if let Some(program) = replaced_program().or_else(|| std::env::current_exe().ok()) {
            let err = std::process::Command::new(program).exec();
            log::error!("could not start again: {err}");
        }
    }
    code
}

/// Options that only print something.
fn run_without_window() -> Option<glib::ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first()?.as_str() {
        "--version" => println!("Transmogrify {}", env!("CARGO_PKG_VERSION")),
        // For testing packages.
        "--check-qwen" => match transmogrify_core::qwen::check() {
            Ok(path) => println!("{} can be loaded", path.display()),
            Err(err) => {
                eprintln!("transmogrify: {err:#}");
                return Some(glib::ExitCode::FAILURE);
            }
        },
        "--list-plugins" => {
            for plugin in transmogrify_plugins::scan(|_| {}) {
                println!(
                    "{}\t{}\t{}",
                    plugin.format.label(),
                    plugin.name,
                    plugin.path
                );
            }
        }
        _ => return control::run(&args),
    }
    Some(glib::ExitCode::SUCCESS)
}

/// Where this program was started from, if another file is there by now.
pub fn replaced_program() -> Option<PathBuf> {
    let link = std::fs::read_link("/proc/self/exe").ok()?;
    let path = PathBuf::from(link.to_str()?.strip_suffix(" (deleted)")?);
    path.is_file().then_some(path)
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
