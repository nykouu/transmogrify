//! The Preferences dialog.

use std::rc::Rc;

use adw::prelude::*;
use transmogrify_core::audio::list_inputs;

use crate::i18n::tr;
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
    page.add(&input_group);

    // ── Performance ───────────────────────────────────────────────────────
    let light = adw::SwitchRow::builder()
        .title(tr("Light Mode"))
        .subtitle(tr(
            "Faster, slightly rougher speech from the built-in voices",
        ))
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

    dialog.add(&page);
    dialog.add(&osc_page(state));
    dialog.present(Some(&state.widgets.window));
}

/// A row for choosing the microphone; changing it reconnects the audio.
pub fn microphone_row(state: &Rc<State>) -> adw::ComboRow {
    let devices = list_inputs();
    let labels = gtk::StringList::new(&[]);
    labels.append(&tr("System Default"));
    for device in &devices {
        labels.append(&device.description);
    }
    let current = state.settings.borrow().input_device.clone();
    let selected = current
        .as_ref()
        .and_then(|name| devices.iter().position(|device| &device.name == name))
        .map_or(0, |index| index as u32 + 1);
    let microphone = adw::ComboRow::builder()
        .title(tr("Microphone"))
        .model(&labels)
        .selected(selected)
        .build();
    microphone.connect_selected_notify({
        let state = state.clone();
        move |row| {
            let choice = match row.selected() {
                0 => None,
                index => devices
                    .get(index as usize - 1)
                    .map(|device| device.name.clone()),
            };
            if state.settings.borrow().input_device == choice {
                return;
            }
            state.settings.borrow_mut().input_device = choice;
            state.settings.borrow().save();
            // Reconnect to the newly chosen microphone.
            let _ = WidgetExt::activate_action(&state.widgets.window, "win.restart-audio", None);
        }
    });
    microphone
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
        .subtitle(tr("Uses VRChat’s ports, follows its mute and an avatar parameter named TransmogrifyPreset"))
        .active(osc.vrchat)
        .build();
    let chatbox = adw::SwitchRow::builder()
        .title(tr("Show Speech in Chatbox"))
        .active(osc.vrchat_chatbox)
        .build();
    let profiles = adw::PreferencesGroup::builder()
        .title(tr("Profiles"))
        .build();
    profiles.add(&vrchat);
    profiles.add(&chatbox);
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
        let (vrchat, chatbox) = (vrchat.clone(), chatbox.clone());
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
            chatbox.set_visible(game);
            chatbox.set_sensitive(on);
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
                settings.save();
            }
            crate::window::start_osc(&state);
        }
    });
    update(false);
    for row in [&enabled, &vrchat, &chatbox] {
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
