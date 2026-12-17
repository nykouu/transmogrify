//! Downloads the speech and voice models from inside the app.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use transmogrify_core::models::{
    download, missing_filter_packages, missing_packages, missing_qwen_packages,
    missing_rvc_packages, models_dir,
};

use crate::i18n::tr;
use crate::window::State;

enum Update {
    /// Bytes downloaded so far, over all models.
    Progress(u64),
    Finished(Result<(), String>),
}

/// Which models to offer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// What recognizes and speaks on the processor, and the filters.
    Everything,
    /// The small ones that microphone filters need.
    Filters,
    /// The voice for graphics cards.
    Qwen,
    /// What RVC voices need.
    Rvc,
}

/// Offers the models that are missing.
pub fn present(state: &Rc<State>, wanted: Wanted) {
    let root = models_dir();
    let missing = match wanted {
        Wanted::Everything => missing_packages(&root),
        Wanted::Filters => missing_filter_packages(&root),
        Wanted::Qwen => missing_qwen_packages(&root),
        Wanted::Rvc => missing_rvc_packages(&root),
    };
    if missing.is_empty() {
        state.toast(&tr("The models are already installed"));
        return;
    }
    let total: u64 = missing.iter().map(|package| package.bytes).sum();

    let dialog = adw::Dialog::builder()
        .title(tr("Models"))
        .content_width(400)
        .build();
    let progress = gtk::ProgressBar::builder()
        .visible(false)
        .show_text(true)
        .build();
    let start = gtk::Button::builder()
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        // Translators: {} is a size in megabytes.
        .label(tr("Download ({} MB)").replace("{}", &(total / 1_000_000).to_string()))
        .build();
    let controls = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    controls.append(&progress);
    controls.append(&start);
    let page = adw::StatusPage::builder()
        .icon_name("folder-download-symbolic")
        .title(match wanted {
            Wanted::Everything => tr("Download Voice Models"),
            Wanted::Filters => tr("Download Filter Models"),
            Wanted::Qwen => tr("Download Qwen3-TTS"),
            Wanted::Rvc => tr("Download RVC"),
        })
        .description(match wanted {
            Wanted::Everything => tr("Speech recognition and the voices run on this computer. Their models are downloaded once and kept in your data folder"),
            Wanted::Filters => tr("Noise suppression and Voice Lock run on this computer. Their models are downloaded once and kept in your data folder"),
            Wanted::Qwen => tr("The most natural voices, made on your graphics card. Needs about 3.5 GB of graphics memory while in use"),
            Wanted::Rvc => tr("Lets RVC voices change yours while you speak, on your graphics card. The voices themselves are not included"),
        })
        .child(&controls)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    toolbar.set_content(Some(&page));
    dialog.set_child(Some(&toolbar));

    let cancel = Arc::new(AtomicBool::new(false));
    let running = Rc::new(Cell::new(false));

    start.connect_clicked({
        let (state, dialog, progress) = (state.clone(), dialog.clone(), progress.clone());
        let (cancel, running, root) = (cancel.clone(), running.clone(), root.clone());
        move |button| {
            if running.replace(true) {
                return;
            }
            button.set_visible(false);
            progress.set_visible(true);

            let (tx, rx) = mpsc::channel();
            std::thread::spawn({
                let (cancel, root, missing) = (cancel.clone(), root.clone(), missing.clone());
                move || {
                    let mut before = 0;
                    for package in &missing {
                        let report = |done: u64| {
                            let _ = tx.send(Update::Progress(before + done));
                        };
                        if let Err(err) = download(package, &root, report, &cancel) {
                            let _ = tx.send(Update::Finished(Err(format!("{err:#}"))));
                            return;
                        }
                        before += package.bytes;
                    }
                    let _ = tx.send(Update::Finished(Ok(())));
                }
            });

            glib::timeout_add_local(Duration::from_millis(100), {
                let (state, dialog, progress, running) = (
                    state.clone(),
                    dialog.clone(),
                    progress.clone(),
                    running.clone(),
                );
                move || {
                    let mut latest = None;
                    while let Ok(update) = rx.try_recv() {
                        latest = Some(update);
                    }
                    match latest {
                        Some(Update::Progress(done)) => {
                            progress.set_fraction((done as f64 / total as f64).min(1.0));
                            progress.set_text(Some(&format!(
                                "{} / {} MB",
                                done / 1_000_000,
                                total / 1_000_000
                            )));
                        }
                        Some(Update::Finished(result)) => {
                            running.set(false);
                            match result {
                                Ok(()) => {
                                    state.toast(&tr("Models installed"));
                                    // Start the voice now that it can load.
                                    let _ = WidgetExt::activate_action(
                                        &state.widgets.window,
                                        "win.restart-audio",
                                        None,
                                    );
                                }
                                Err(message) if message.contains("cancelled") => {}
                                Err(message) => {
                                    log::error!("model download failed: {message}");
                                    state.toast(&tr(
                                        "The download failed. Check the network and try again",
                                    ));
                                }
                            }
                            dialog.force_close();
                            return glib::ControlFlow::Break;
                        }
                        None => {}
                    }
                    glib::ControlFlow::Continue
                }
            });
        }
    });

    // Closing the dialog stops a download in progress.
    dialog.connect_closed(move |_| cancel.store(true, Ordering::Relaxed));
    dialog.present(Some(&state.widgets.window));
}
