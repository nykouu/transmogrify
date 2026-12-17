//! The first-run tour: pick a microphone, learn where voices are, and a
//! reminder to select the virtual microphone in other apps.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use transmogrify_core::models::{models_dir, stt_installed};

use crate::i18n::tr;
use crate::preferences::microphone_row;
use crate::window::State;

pub fn present(state: &Rc<State>) {
    let dialog = adw::Dialog::builder()
        .title(tr("Welcome"))
        .content_width(440)
        .content_height(560)
        .build();
    let carousel = adw::Carousel::builder()
        .vexpand(true)
        .allow_long_swipes(false)
        .build();

    // ── 1. Welcome ────────────────────────────────────────────────────────
    carousel.append(
        &adw::StatusPage::builder()
            .icon_name("audio-input-microphone-symbolic")
            .title(tr("Speak in Another Voice"))
            .description(tr(
                "Transmogrify listens to your microphone and gives other apps a new microphone that speaks in the voice you pick",
            ))
            .hexpand(true)
            .build(),
    );

    // ── 2. Microphone ─────────────────────────────────────────────────────
    let level = gtk::LevelBar::builder()
        .min_value(0.0)
        .max_value(1.0)
        .width_request(120)
        .valign(gtk::Align::Center)
        .build();
    let level_row = adw::ActionRow::builder()
        .title(tr("Say Something"))
        .subtitle(tr("The bar moves when the microphone hears you"))
        .build();
    level_row.add_suffix(&level);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&microphone_row(state));
    list.append(&level_row);
    carousel.append(&step(&tr("Pick Your Microphone"), None, &list));
    glib::timeout_add_local(Duration::from_millis(50), {
        let state = Rc::downgrade(state);
        let level = level.downgrade();
        move || {
            let (Some(state), Some(level)) = (state.upgrade(), level.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            level.set_value(state.input_level.get());
            glib::ControlFlow::Continue
        }
    });

    // ── 3. Voices ─────────────────────────────────────────────────────────
    let voices_text = if stt_installed(&models_dir()) {
        tr("You start with your real voice. Pick another one in the Presets tab, or make your own from a short recording. Then click the big icon to switch between that voice and your real one")
    } else {
        tr("The voice models are not installed yet. Use the Download button in the main window. Until then your real voice is passed through")
    };
    carousel.append(
        &adw::StatusPage::builder()
            .icon_name("view-grid-symbolic")
            .title(tr("Choose a Voice"))
            .description(voices_text)
            .hexpand(true)
            .build(),
    );

    // ── 4. Select the virtual microphone ──────────────────────────────────
    let mic_name = state.engine.borrow().as_ref().map_or_else(
        || "Transmogrify Mic".to_string(),
        |engine| engine.config().mic_description.clone(),
    );
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text(tr("Copy Device Name"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    copy.connect_clicked({
        let mic_name = mic_name.clone();
        move |button| button.clipboard().set_text(&mic_name)
    });
    let mic_row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&mic_name))
        .subtitle(tr("Virtual microphone"))
        .build();
    mic_row.add_suffix(&copy);
    let mic_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    mic_list.append(&mic_row);
    carousel.append(&step(
        &tr("Select the Virtual Mic"),
        Some(&tr(
            "To use your voices in other apps, set the input device to this microphone",
        )),
        &mic_list,
    ));

    // ── Navigation ────────────────────────────────────────────────────────
    let dots = adw::CarouselIndicatorDots::builder()
        .carousel(&carousel)
        .build();
    let next = gtk::Button::builder()
        .label(tr("Next"))
        .halign(gtk::Align::Center)
        .width_request(220)
        .css_classes(["pill", "suggested-action"])
        .build();
    let update_label = {
        let next = next.clone();
        move |carousel: &adw::Carousel| {
            let last = carousel.position().round() as u32 + 1 >= carousel.n_pages();
            next.set_label(&if last { tr("Done") } else { tr("Next") });
        }
    };
    carousel.connect_position_notify(update_label);
    next.connect_clicked({
        let (carousel, dialog) = (carousel.clone(), dialog.clone());
        move |_| {
            let page = carousel.position().round() as u32;
            if page + 1 >= carousel.n_pages() {
                dialog.close();
            } else {
                carousel.scroll_to(&carousel.nth_page(page + 1), true);
            }
        }
    });

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_bottom(24)
        .build();
    content.append(&carousel);
    content.append(&dots);
    content.append(&next);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    toolbar.set_content(Some(&content));
    dialog.set_child(Some(&toolbar));

    // However the tour ends, it is not shown again automatically.
    dialog.connect_closed({
        let state = state.clone();
        move |_| {
            if !state.settings.borrow().tour_done {
                state.settings.borrow_mut().tour_done = true;
                state.settings.borrow().save();
            }
        }
    });
    dialog.present(Some(&state.widgets.window));
}

/// A tour page with a heading, an optional explanation and some controls.
fn step(title: &str, description: Option<&str>, controls: &impl IsA<gtk::Widget>) -> gtk::Box {
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .valign(gtk::Align::Center)
        .hexpand(true)
        .margin_start(24)
        .margin_end(24)
        .build();
    column.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["title-1"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build(),
    );
    if let Some(description) = description {
        column.append(
            &gtk::Label::builder()
                .label(description)
                .css_classes(["dimmed"])
                .wrap(true)
                .justify(gtk::Justification::Center)
                .build(),
        );
    }
    controls.set_margin_top(12);
    column.append(controls);
    column
}
