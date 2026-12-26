//! Filter profiles in the app: the Processing page shows and edits the
//! profile of the voice in use, and switching voices switches filters.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use transmogrify_core::filter_profiles::{Profile, STANDARD};
use transmogrify_core::presets::ActiveVoice;

use crate::i18n::tr;
use crate::processing_view;
use crate::window::State;

/// What a profile is called in the app.
pub fn profile_name(profile: &Profile) -> String {
    if profile.id == STANDARD {
        // Translators: the filter profile every voice uses unless told otherwise.
        tr("Standard")
    } else {
        profile.name.clone()
    }
}

/// A list to choose a profile from, for the voice dialogs. Returns the row
/// and the ids in its order.
pub fn chooser_row(state: &State, selected: Option<&str>) -> (adw::ComboRow, Vec<String>) {
    let profiles = state.filter_profiles.list();
    let names: Vec<String> = profiles.iter().map(profile_name).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let ids: Vec<String> = profiles.into_iter().map(|p| p.id).collect();
    let selected = selected.unwrap_or(STANDARD);
    let row = adw::ComboRow::builder()
        .title(tr("Filters"))
        .subtitle(tr(
            "The filter profile this voice uses. Edit them on the Processing page",
        ))
        .model(&gtk::StringList::new(&names))
        .selected(ids.iter().position(|id| id == selected).unwrap_or(0) as u32)
        .build();
    (row, ids)
}

/// The profile a chooser row is set to, as a preset stores it.
pub fn chosen(row: &adw::ComboRow, ids: &[String]) -> Option<String> {
    ids.get(row.selected() as usize)
        .filter(|id| id.as_str() != STANDARD)
        .cloned()
}

/// The menu beside the profile list.
pub fn menu_button() -> gtk::MenuButton {
    let menu = gio::Menu::new();
    menu.append(Some(&tr("New Profile…")), Some("win.new-filter-profile"));
    menu.append(Some(&tr("Rename…")), Some("win.rename-filter-profile"));
    menu.append(Some(&tr("Remove")), Some("win.remove-filter-profile"));
    gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(tr("Profile Options"))
        .menu_model(&menu)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

pub fn connect(state: &Rc<State>) {
    let window = &state.widgets.window;
    let action = |name: &str, run: fn(&Rc<State>)| {
        let action = gio::SimpleAction::new(name, None);
        let state = Rc::downgrade(state);
        action.connect_activate(move |_, _| {
            if let Some(state) = state.upgrade() {
                run(&state);
            }
        });
        window.add_action(&action);
    };
    action("new-filter-profile", |state| ask_name(state, None));
    action("rename-filter-profile", |state| {
        let id = state.filter_profile.borrow().clone();
        ask_name(state, Some(id));
    });
    action("remove-filter-profile", remove);

    state.processing_view.profile.connect_selected_notify({
        let state = Rc::downgrade(state);
        move |row| {
            let Some(state) = state.upgrade() else {
                return;
            };
            if state.processing_view.syncing.get() {
                return;
            }
            let id = state
                .processing_view
                .profile_ids
                .borrow()
                .get(row.selected() as usize)
                .cloned();
            if let Some(id) = id {
                assign(&state, &id);
            }
        }
    });
    sync(state);
}

/// Shows the profiles, and which one the voice in use has.
pub fn sync(state: &State) {
    let view = &state.processing_view;
    let profiles = state.filter_profiles.list();
    let names: Vec<String> = profiles.iter().map(profile_name).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let current = state.filter_profile.borrow().clone();
    let at = profiles.iter().position(|p| p.id == current).unwrap_or(0);
    view.syncing.set(true);
    view.profile.set_model(Some(&gtk::StringList::new(&names)));
    view.profile.set_selected(at as u32);
    view.syncing.set(false);
    view.profile_ids
        .replace(profiles.into_iter().map(|p| p.id).collect());
    // Translators: {} is the name of a voice, which uses these filters.
    view.profile
        .set_subtitle(&tr("For {}").replace("{}", &state.voice_name()));
    let own = current != STANDARD;
    for name in ["rename-filter-profile", "remove-filter-profile"] {
        if let Some(action) = state
            .widgets
            .window
            .lookup_action(name)
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(own);
        }
    }
}

/// Uses the filters of the active voice, saving the ones in use first.
pub fn follow_voice(state: &State) {
    let wanted = state.profile_of(&state.active.borrow().clone());
    if *state.filter_profile.borrow() != wanted {
        switch_to(state, wanted);
    } else {
        sync(state);
    }
}

fn switch_to(state: &State, id: String) {
    state.save_filters();
    let earlier = state.settings.borrow().noise_suppression;
    let new = state.filter_profiles.load(&id, earlier);
    let old = state.processing.replace(new);
    state.filter_profile.replace(id);
    // While the window is still being built, the engine starts with these.
    if let Some(state) = state.rc() {
        processing_view::replaced(&state, &old);
    }
    sync(state);
}

/// Gives the active voice a profile and uses it.
fn assign(state: &Rc<State>, id: &str) {
    let active = state.active.borrow().clone();
    let stored = (id != STANDARD).then(|| id.to_string());
    match &active {
        ActiveVoice::Preset(preset_id) => {
            let preset = state
                .presets
                .borrow()
                .iter()
                .find(|p| &p.id == preset_id)
                .cloned();
            if let Some(mut preset) = preset {
                preset.filters = stored;
                if let Err(err) = state.store.save(&preset) {
                    log::error!("could not save the voice: {err:#}");
                    state.toast(&tr("The voice could not be saved"));
                    sync(state);
                    return;
                }
                state.presets.replace(state.store.list());
            }
        }
        other => {
            let mut settings = state.settings.borrow_mut();
            match stored {
                Some(id) => settings.voice_filters.insert(other.key().to_string(), id),
                None => settings.voice_filters.remove(other.key()),
            };
            settings.save();
        }
    }
    follow_voice(state);
}

/// Asks for the name of a new profile, or a new name for `rename`.
fn ask_name(state: &Rc<State>, rename: Option<String>) {
    let current = rename
        .as_deref()
        .and_then(|id| state.filter_profiles.name(id));
    let dialog = adw::AlertDialog::builder()
        .heading(if rename.is_some() {
            tr("Rename Profile")
        } else {
            tr("New Filter Profile")
        })
        .body(if rename.is_some() {
            String::new()
        } else {
            tr("It starts with the filters shown now, and the voice in use switches to it")
        })
        .build();
    let entry = gtk::Entry::builder()
        .text(current.unwrap_or_default())
        .placeholder_text(tr("Name"))
        .activates_default(true)
        .build();
    dialog.set_extra_child(Some(&entry));
    let confirm = if rename.is_some() {
        tr("Rename")
    } else {
        tr("Create")
    };
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("ok", &confirm)]);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("ok", !entry.text().trim().is_empty());
    entry.connect_changed({
        let dialog = dialog.downgrade();
        move |entry| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_enabled("ok", !entry.text().trim().is_empty());
            }
        }
    });
    dialog.connect_response(Some("ok"), {
        let state = state.clone();
        move |_, _| {
            let name = entry.text();
            match &rename {
                Some(id) => {
                    if let Err(err) = state.filter_profiles.rename(id, &name) {
                        log::warn!("could not rename the profile: {err:#}");
                        state.toast(&tr("The profile could not be saved"));
                    }
                    sync(&state);
                }
                None => {
                    state.save_filters();
                    let chain = state.processing.borrow().clone();
                    match state.filter_profiles.create(&name, &chain) {
                        Ok(id) => {
                            // The same filters: nothing to load.
                            state.filter_profile.replace(id.clone());
                            assign(&state, &id);
                        }
                        Err(err) => {
                            log::warn!("could not make the profile: {err:#}");
                            state.toast(&tr("The profile could not be saved"));
                        }
                    }
                }
            }
        }
    });
    dialog.present(Some(&state.widgets.window));
    glib::idle_add_local_once(move || {
        entry_focus(&dialog);
    });
}

fn entry_focus(dialog: &adw::AlertDialog) {
    if let Some(child) = dialog.extra_child() {
        child.grab_focus();
    }
}

/// Removes the profile in use, after asking; its voices use the standard
/// one.
fn remove(state: &Rc<State>) {
    let id = state.filter_profile.borrow().clone();
    let Some(name) = state.filter_profiles.name(&id) else {
        return;
    };
    let users: Vec<String> = state
        .presets
        .borrow()
        .iter()
        .filter(|p| p.filters.as_deref() == Some(id.as_str()))
        .map(|p| p.name.clone())
        .collect();
    let dialog = adw::AlertDialog::builder()
        // Translators: {} is the name of a filter profile.
        .heading(tr("Remove “{}”?").replace("{}", &name))
        .body(if users.len() > 1 {
            tr("The voices that use it will use the standard filters")
        } else {
            tr("Its voice will use the standard filters")
        })
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("remove", &tr("Remove"))]);
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("remove"), {
        let state = state.clone();
        move |_, _| {
            if let Err(err) = state.filter_profiles.delete(&id) {
                log::warn!("could not remove the profile: {err:#}");
                state.toast(&tr("The profile could not be removed"));
                return;
            }
            let presets = state.presets.borrow().clone();
            for mut preset in presets {
                if preset.filters.as_deref() == Some(id.as_str()) {
                    preset.filters = None;
                    if let Err(err) = state.store.save(&preset) {
                        log::warn!("could not save {}: {err:#}", preset.id);
                    }
                }
            }
            state.presets.replace(state.store.list());
            {
                let mut settings = state.settings.borrow_mut();
                settings.voice_filters.retain(|_, profile| *profile != id);
                settings.save();
            }
            // Nothing to save: the profile is gone.
            state.filter_profile.replace(STANDARD.to_string());
            let earlier = state.settings.borrow().noise_suppression;
            let new = state.filter_profiles.load(STANDARD, earlier);
            let old = state.processing.replace(new);
            processing_view::replaced(&state, &old);
            follow_voice(&state);
        }
    });
    dialog.present(Some(&state.widgets.window));
}
