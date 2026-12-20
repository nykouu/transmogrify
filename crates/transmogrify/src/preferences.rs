//! The Preferences dialog.

use std::rc::Rc;

use adw::prelude::*;
use transmogrify_core::audio::list_inputs;
use transmogrify_core::models::{missing_qwen_packages, missing_rvc_packages, models_dir};
use transmogrify_core::qwen;

use crate::autostart;
use crate::i18n::tr;
use crate::shortcuts;
use crate::window::State;

pub fn present(state: &Rc<State>) {
    let dialog = adw::PreferencesDialog::new();
    let page = adw::PreferencesPage::builder()
        .title(tr("Audio"))
        .icon_name("audio-input-microphone-symbolic")
        .build();

    let microphone = microphone_row(state);
    let input_group = adw::PreferencesGroup::builder().title(tr("Input")).build();
    input_group.add(&microphone);
    input_group.add(&pause_row(state));
    input_group.add(&push_to_talk_row(state));
    input_group.add(&words_row(state, &dialog));
    page.add(&input_group);

    // ── Performance ───────────────────────────────────────────────────────
    let light = adw::SwitchRow::builder()
        .title(tr("Light Mode"))
        .subtitle(tr("Faster, but rougher speech"))
        .active(state.settings.borrow().light_mode)
        .build();
    light.connect_active_notify({
        let state = state.clone();
        move |row| {
            state.settings.borrow_mut().light_mode = row.is_active();
            state.settings.borrow().save();
            crate::window::reapply_voice(&state);
        }
    });
    let performance_group = adw::PreferencesGroup::builder()
        .title(tr("Performance"))
        .build();
    performance_group.add(&light);
    page.add(&performance_group);
    page.add(&graphics_group(&dialog));

    // ── Failure behaviour ─────────────────────────────────────────────────
    let fallback = adw::SwitchRow::builder()
        .title(tr("Fall Back to Microphone"))
        .subtitle(tr(
            "If the voice stops working, switch to the real voice instead of going silent",
        ))
        .action_name("win.fall-back")
        .build();
    let failure_group = adw::PreferencesGroup::builder()
        .title(tr("When the Voice Fails"))
        .build();
    failure_group.add(&fallback);
    page.add(&failure_group);

    dialog.add(&general_page(state));
    dialog.add(&page);
    dialog.add(&shortcuts_page(state));
    dialog.add(&osc_page(state));
    dialog.connect_closed({
        let state = state.clone();
        move |_| state.shortcuts.connect_changed(None)
    });
    dialog.present(Some(&state.widgets.window));
}

/// How many words are listened for.
fn words_subtitle(count: usize) -> String {
    if count == 0 {
        tr("Names and game terms for speech recognition to get right")
    } else {
        // Translators: {} is how many words.
        tr("{} words").replace("{}", &count.to_string())
    }
}

/// Words speech recognition listens for, edited one per line.
fn words_row(state: &Rc<State>, dialog: &adw::PreferencesDialog) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr("Words to Listen For"))
        .subtitle(words_subtitle(state.settings.borrow().words.len()))
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row.connect_activated({
        let (state, dialog) = (state.clone(), dialog.clone());
        move |row| {
            let page = words_page(&state, row);
            dialog.push_subpage(&page);
        }
    });
    row
}

fn words_page(state: &Rc<State>, row: &adw::ActionRow) -> adw::NavigationPage {
    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(&state.settings.borrow().words.join("\n"));
    let view = gtk::TextView::builder()
        .buffer(&buffer)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .accepts_tab(false)
        .build();
    view.update_property(&[gtk::accessible::Property::Label(&tr("Words to listen for"))]);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .vexpand(true)
        .min_content_height(240)
        .css_classes(["card"])
        .build();
    let explanation = gtk::Label::builder()
        .label(tr(
            "One per line, written exactly as they should appear, capitals included: \
             names, places, game terms. Speech recognition listens for them, and writes \
             words that sound like them this way.",
        ))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&explanation);
    content.append(&scrolled);
    let clamp = adw::Clamp::builder().child(&content).build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&clamp));
    let page = adw::NavigationPage::builder()
        .title(tr("Words to Listen For"))
        .child(&toolbar)
        .build();
    page.connect_hidden({
        let (state, row) = (state.clone(), row.clone());
        move |_| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let mut words: Vec<String> = Vec::new();
            for line in text.lines() {
                let word = line.split_whitespace().collect::<Vec<_>>().join(" ");
                if !word.is_empty() && !words.contains(&word) {
                    words.push(word);
                }
            }
            if words == state.settings.borrow().words {
                return;
            }
            row.set_subtitle(&words_subtitle(words.len()));
            state.settings.borrow_mut().words = words.clone();
            state.settings.borrow().save();
            if let Some(pipeline) = state.pipeline.borrow().as_ref() {
                pipeline.listen_for(words);
            }
        }
    });
    page
}

/// Push-to-talk: the microphone is only on while a key is held.
fn push_to_talk_row(state: &Rc<State>) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(tr("Push to Talk"))
        .subtitle(tr(
            "The microphone is only on while you hold the Push to Talk key, set in Shortcuts",
        ))
        .active(state.settings.borrow().push_to_talk)
        .build();
    row.connect_active_notify({
        let state = state.clone();
        move |row| {
            state.settings.borrow_mut().push_to_talk = row.is_active();
            state.settings.borrow().save();
            crate::window::set_talking(&state, false);
            crate::window::apply_talk(&state);
        }
    });
    row
}

/// Starting at login and the tray icon.
fn general_page(state: &Rc<State>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr("General"))
        .icon_name("preferences-system-symbolic")
        .build();

    let login = adw::SwitchRow::builder()
        .title(tr("Start at Login"))
        .subtitle(tr("Your microphone is ready as soon as the computer is"))
        .active(autostart::is_enabled())
        .build();
    let hidden = adw::SwitchRow::builder()
        .title(tr("Start in the Background"))
        .subtitle(tr("Keeps the window closed at login"))
        .active(state.settings.borrow().start_hidden)
        .sensitive(login.is_active())
        .build();
    let tray = adw::SwitchRow::builder()
        .title(tr("Show Tray Icon"))
        .subtitle(tr("Open the window, mute and switch voices from the tray"))
        .active(state.settings.borrow().tray)
        .build();

    login.connect_active_notify({
        let (state, hidden, tray) = (state.clone(), hidden.clone(), tray.clone());
        move |row| {
            let on = row.is_active();
            if let Err(err) = autostart::set_enabled(on) {
                log::warn!("could not change starting at login: {err}");
                state.toast(&tr("This could not be changed"));
            }
            hidden.set_sensitive(on);
            // Without an icon, an app without a window is hard to find.
            if on && hidden.is_active() {
                tray.set_active(true);
            }
        }
    });
    hidden.connect_active_notify({
        let state = state.clone();
        move |row| {
            state.settings.borrow_mut().start_hidden = row.is_active();
            state.settings.borrow().save();
        }
    });
    tray.connect_active_notify({
        let state = state.clone();
        move |row| {
            state.settings.borrow_mut().tray = row.is_active();
            state.settings.borrow().save();
            crate::window::apply_tray(&state);
        }
    });

    let startup = adw::PreferencesGroup::builder()
        .title(tr("Startup"))
        .build();
    startup.add(&login);
    startup.add(&hidden);
    let icon = adw::PreferencesGroup::builder().title(tr("Tray")).build();
    icon.add(&tray);
    let notify = adw::SwitchRow::builder()
        .title(tr("Notifications"))
        .subtitle(tr(
            "While the window is closed, show when you mute or switch voices",
        ))
        .active(state.settings.borrow().notifications)
        .build();
    notify.connect_active_notify({
        let state = state.clone();
        move |row| {
            state.settings.borrow_mut().notifications = row.is_active();
            state.settings.borrow().save();
        }
    });
    icon.add(&notify);
    page.add(&startup);
    page.add(&icon);
    page
}

/// The voices made on the graphics card.
fn graphics_group(dialog: &adw::PreferencesDialog) -> adw::PreferencesGroup {
    let included = qwen::library().is_some();
    let missing = missing_qwen_packages(&models_dir());
    let row = adw::ActionRow::builder()
        .title(tr("Qwen3-TTS"))
        .subtitle(match (included, missing.is_empty()) {
            (false, _) => tr("Not part of this installation"),
            (true, true) => tr("Installed. Voices made from recordings use it"),
            (true, false) => {
                tr("More natural voices from recordings, with less delay. Needs a graphics card")
            }
        })
        .build();
    if included && !missing.is_empty() {
        row.add_suffix(&download_button(dialog, "win.download-qwen"));
    }
    let missing = !missing_rvc_packages(&models_dir()).is_empty();
    let rvc_row = adw::ActionRow::builder()
        .title(tr("RVC"))
        .subtitle(if missing {
            tr("Voices that change yours while you speak. Needs a graphics card")
        } else {
            tr("Installed. Add RVC voices in Presets")
        })
        .build();
    if missing {
        rvc_row.add_suffix(&download_button(dialog, "win.download-rvc"));
    }
    let group = adw::PreferencesGroup::builder()
        .title(tr("Graphics Card"))
        .build();
    group.add(&row);
    group.add(&rvc_row);
    group
}

/// Closes Preferences and offers a download.
fn download_button(dialog: &adw::PreferencesDialog, action: &'static str) -> gtk::Button {
    let button = gtk::Button::builder()
        .label(tr("Download…"))
        .valign(gtk::Align::Center)
        .build();
    button.connect_clicked({
        let dialog = dialog.downgrade();
        move |button| {
            let window = button.root().and_downcast::<gtk::Window>();
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
            if let Some(window) = window {
                let _ = WidgetExt::activate_action(&window, action, None);
            }
        }
    });
    button
}

/// The silence that ends a phrase.
fn pause_row(state: &Rc<State>) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(0.3, 1.5, 0.1);
    row.set_digits(1);
    row.set_title(&tr("Pause Before Speaking"));
    row.set_subtitle(&tr(
        "Seconds of silence that end a sentence. Longer keeps sentences whole, shorter answers sooner",
    ));
    row.set_value(f64::from(state.settings.borrow().pause));
    row.connect_value_notify({
        let state = state.clone();
        move |row| {
            let pause = row.value() as f32;
            state.settings.borrow_mut().pause = pause;
            state.settings.borrow().save();
            if let Some(pipeline) = state.pipeline.borrow().as_ref() {
                pipeline.set_pause(pause);
            }
        }
    });
    row
}

/// A row for choosing the microphone; changing it reconnects the audio.
pub fn microphone_row(state: &Rc<State>) -> adw::ComboRow {
    let devices = list_inputs();
    let labels = gtk::StringList::new(&[]);
    labels.append(&tr("System Default"));
    for device in &devices {
        labels.append(&device.description);
    }
    let (current, called) = {
        let settings = state.settings.borrow();
        (
            settings.input_device.clone(),
            settings.input_device_name.clone(),
        )
    };
    let selected = current
        .as_ref()
        .and_then(|name| {
            devices
                .iter()
                .position(|device| &device.name == name)
                .or_else(|| {
                    devices
                        .iter()
                        .position(|device| Some(&device.description) == called.as_ref())
                })
        })
        .map_or(0, |index| index as u32 + 1);
    let microphone = adw::ComboRow::builder()
        .title(tr("Microphone"))
        .model(&labels)
        .selected(selected)
        .build();
    microphone.connect_selected_notify({
        let state = state.clone();
        move |row| {
            let device = match row.selected() {
                0 => None,
                index => devices.get(index as usize - 1),
            };
            let choice = device.map(|device| device.name.clone());
            if state.settings.borrow().input_device == choice {
                return;
            }
            {
                let mut settings = state.settings.borrow_mut();
                settings.input_device = choice;
                settings.input_device_name = device.map(|device| device.description.clone());
            }
            state.settings.borrow().save();
            // Reconnect to the newly chosen microphone.
            let _ = WidgetExt::activate_action(&state.widgets.window, "win.restart-audio", None);
        }
    });
    microphone
}

/// Keys that work while another app has the focus.
fn shortcuts_page(state: &Rc<State>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr("Shortcuts"))
        .icon_name("preferences-desktop-keyboard-shortcuts-symbolic")
        .build();
    let available = state.shortcuts.available();
    let group = adw::PreferencesGroup::builder()
        .title(tr("Global Shortcuts"))
        .description(if available {
            tr("Keys that work while you are in another app. Your desktop asks for them and remembers them")
        } else {
            tr("Your desktop does not let apps set global keys. Copy a command and tie it to a key in the desktop’s keyboard settings")
        })
        .build();
    if available {
        let choose = gtk::Button::builder()
            .label(tr("Choose Keys…"))
            .valign(gtk::Align::Center)
            .build();
        choose.connect_clicked({
            let state = state.clone();
            move |_| shortcuts::choose(&state)
        });
        group.set_header_suffix(Some(&choose));
    }
    page.add(&group);

    let list = adw::PreferencesGroup::builder()
        .title(tr("Actions"))
        .build();
    let mut keys = Vec::new();
    for action in shortcuts::actions(state) {
        let command = action.command();
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(&action.title)
            .title_lines(1)
            .subtitle(&command)
            .subtitle_lines(1)
            .build();
        let key = gtk::Label::builder().css_classes(["dimmed"]).build();
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(tr("Copy Command"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        copy.connect_clicked(move |button| button.clipboard().set_text(&command));
        row.add_suffix(&key);
        row.add_suffix(&copy);
        list.add(&row);
        keys.push((action.id, key));
    }
    page.add(&list);

    let show = {
        let state = Rc::downgrade(state);
        move || {
            let Some(state) = state.upgrade() else {
                return;
            };
            for (id, label) in &keys {
                label.set_label(&state.shortcuts.key(id).unwrap_or_default());
            }
        }
    };
    show();
    state.shortcuts.connect_changed(Some(Box::new(show)));
    page
}

/// OSC control, with VRChat as an optional profile on top.
fn osc_page(state: &Rc<State>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr("OSC"))
        .icon_name("network-transmit-receive-symbolic")
        .build();
    let osc = state.settings.borrow().osc.clone();

    let enabled = adw::SwitchRow::builder()
        .title(tr("Enable OSC"))
        .subtitle(tr("Lets other programs switch voices, mute and speak text"))
        .active(osc.enabled)
        .build();
    let listen = adw::SpinRow::with_range(1024.0, 65535.0, 1.0);
    listen.set_title(&tr("Listen Port"));
    listen.set_value(f64::from(osc.listen_port));
    let host = adw::EntryRow::builder()
        .title(tr("Send To Host"))
        .text(osc.send_host)
        .build();
    let send = adw::SpinRow::with_range(1024.0, 65535.0, 1.0);
    send.set_title(&tr("Send To Port"));
    send.set_value(f64::from(osc.send_port));

    let general = adw::PreferencesGroup::builder()
        .description(tr(
            "Addresses start with /transmogrify/: preset, mute, source and say",
        ))
        .build();
    general.add(&enabled);
    general.add(&listen);
    general.add(&host);
    general.add(&send);
    page.add(&general);

    let vrchat = adw::SwitchRow::builder()
        .title(tr("VRChat"))
        .subtitle(tr(
            "Follows VRChat’s mute and an avatar parameter named TransmogrifyPreset",
        ))
        .active(osc.vrchat)
        .build();
    let chatbox = adw::SwitchRow::builder()
        .title(tr("Show Speech in Chatbox"))
        .active(osc.vrchat_chatbox)
        .build();
    let query = adw::SwitchRow::builder()
        .title(tr("Work Beside Other OSC Tools"))
        .subtitle(tr("VRChat finds Transmogrify on the network (OSCQuery). Off, Transmogrify takes VRChat’s port 9001 for itself"))
        .active(osc.vrchat_query)
        .build();
    let profiles = adw::PreferencesGroup::builder()
        .title(tr("Profiles"))
        .build();
    profiles.add(&vrchat);
    profiles.add(&chatbox);
    profiles.add(&query);
    page.add(&profiles);

    // Controls that do not apply are hidden or greyed out.
    let update = Rc::new({
        let (state, enabled, listen, host, send) = (
            state.clone(),
            enabled.clone(),
            listen.clone(),
            host.clone(),
            send.clone(),
        );
        let (vrchat, chatbox, query) = (vrchat.clone(), chatbox.clone(), query.clone());
        move |apply: bool| {
            let on = enabled.is_active();
            let game = vrchat.is_active();
            // VRChat fixes the ports, so the manual ones are not used.
            for row in [
                listen.upcast_ref::<gtk::Widget>(),
                host.upcast_ref(),
                send.upcast_ref(),
            ] {
                row.set_sensitive(on && !game);
            }
            vrchat.set_sensitive(on);
            for row in [&chatbox, &query] {
                row.set_visible(game);
                row.set_sensitive(on);
            }
            if !apply {
                return;
            }
            {
                let mut settings = state.settings.borrow_mut();
                settings.osc.enabled = on;
                settings.osc.listen_port = listen.value() as u16;
                settings.osc.send_host = host.text().trim().to_string();
                settings.osc.send_port = send.value() as u16;
                settings.osc.vrchat = game;
                settings.osc.vrchat_chatbox = chatbox.is_active();
                settings.osc.vrchat_query = query.is_active();
                settings.save();
            }
            crate::window::start_osc(&state);
        }
    });
    update(false);
    for row in [&enabled, &vrchat, &chatbox, &query] {
        let update = update.clone();
        row.connect_active_notify(move |_| update(true));
    }
    for row in [&listen, &send] {
        let update = update.clone();
        row.connect_value_notify(move |_| update(true));
    }
    host.connect_apply({
        let update = update.clone();
        move |_| update(true)
    });
    host.set_show_apply_button(true);
    page
}
