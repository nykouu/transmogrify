//! The Presets view: a grid of voice cards.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use transmogrify_core::models::{models_dir, voice_installed};
use transmogrify_core::presets::{
    ActiveVoice, CloneEngine, Preset, PresetStore, PresetVoice, RvcTuning, EXPORT_EXTENSION,
    EXPRESSION_RANGE, MAX_PITCH,
};
use transmogrify_core::rvc::TARGET_RANGE;
use transmogrify_core::tts::VoiceModel;

use crate::i18n::tr;
use crate::window::{activate_voice, refresh, State};

const CARD_AVATAR: i32 = 64;

/// Registers the window actions the cards' menus use.
pub fn install_actions(state: &Rc<State>) {
    let window = &state.widgets.window;

    let use_action = gio::SimpleAction::new("use-preset", Some(glib::VariantTy::STRING));
    use_action.connect_activate({
        let state = state.clone();
        move |_, id| {
            let id = id
                .and_then(|v| v.str().map(str::to_string))
                .unwrap_or_default();
            activate_voice(&state, ActiveVoice::parse(&id));
            state.widgets.stack.set_visible_child_name("voice");
        }
    });
    window.add_action(&use_action);

    let delete_action = gio::SimpleAction::new("delete-preset", Some(glib::VariantTy::STRING));
    delete_action.connect_activate({
        let state = state.clone();
        move |_, id| {
            if let Some(id) = id.and_then(|v| v.str().map(str::to_string)) {
                confirm_delete(&state, &id);
            }
        }
    });
    window.add_action(&delete_action);

    let picture_action = gio::SimpleAction::new("preset-picture", Some(glib::VariantTy::STRING));
    picture_action.connect_activate({
        let state = state.clone();
        move |_, id| {
            if let Some(id) = id.and_then(|v| v.str().map(str::to_string)) {
                choose_picture(&state, id);
            }
        }
    });
    window.add_action(&picture_action);

    let edit_action = gio::SimpleAction::new("edit-preset", Some(glib::VariantTy::STRING));
    edit_action.connect_activate({
        let state = state.clone();
        move |_, id| {
            if let Some(id) = id.and_then(|v| v.str().map(str::to_string)) {
                edit(&state, &id);
            }
        }
    });
    window.add_action(&edit_action);

    let export_action = gio::SimpleAction::new("export-preset", Some(glib::VariantTy::STRING));
    export_action.connect_activate({
        let state = state.clone();
        move |_, id| {
            if let Some(id) = id.and_then(|v| v.str().map(str::to_string)) {
                export(&state, &id);
            }
        }
    });
    window.add_action(&export_action);

    let import_action = gio::SimpleAction::new("import-voice", None);
    import_action.connect_activate({
        let state = state.clone();
        move |_, _| choose_import(&state)
    });
    window.add_action(&import_action);

    // Used when a voice file is opened from the file manager.
    let import_file_action = gio::SimpleAction::new("import-file", Some(glib::VariantTy::STRING));
    import_file_action.connect_activate({
        let state = state.clone();
        move |_, path| {
            if let Some(path) = path.and_then(|v| v.str().map(std::path::PathBuf::from)) {
                confirm_import(&state, &path);
            }
        }
    });
    window.add_action(&import_file_action);

    // Voice files can also be dropped onto the window.
    let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop.connect_drop({
        let state = state.clone();
        move |_, value, _, _| {
            let Ok(files) = value.get::<gdk::FileList>() else {
                return false;
            };
            let mut accepted = false;
            for path in files.files().iter().filter_map(|file| file.path()) {
                if path.extension().is_some_and(|ext| ext == EXPORT_EXTENSION) {
                    confirm_import(&state, &path);
                    accepted = true;
                }
            }
            accepted
        }
    });
    window.add_controller(drop);

    let no_picture_action =
        gio::SimpleAction::new("preset-no-picture", Some(glib::VariantTy::STRING));
    no_picture_action.connect_activate({
        let state = state.clone();
        move |_, id| {
            if let Some(id) = id.and_then(|v| v.str().map(str::to_string)) {
                set_picture(&state, &id, None);
            }
        }
    });
    window.add_action(&no_picture_action);
}

/// Rebuilds the grid from the presets in the state.
pub fn rebuild(state: &State) {
    let grid = &state.widgets.grid;
    grid.remove_all();

    let active = state.active.borrow().clone();
    for (voice, name, kind) in [
        (ActiveVoice::None, tr("None"), tr("Processing only")),
        (ActiveVoice::Default, tr("Default Voice"), tr("Built in")),
    ] {
        let is_active = active == voice;
        grid.insert(&card(state, &voice, None, &name, &kind, is_active), -1);
    }
    for preset in state.presets.borrow().iter() {
        let kind = match preset.voice {
            PresetVoice::Cloned => tr("Cloned"),
            PresetVoice::Builtin { .. } => tr("Built-in voice"),
            // Translators: a kind of voice; RVC is a name.
            PresetVoice::Rvc { .. } => tr("RVC"),
            // Translators: a kind of voice; DiffSinger is a name.
            PresetVoice::Utau { .. } if state.store.is_diffsinger(&preset.id) => tr("DiffSinger"),
            // Translators: a kind of voice; UTAU is a name.
            PresetVoice::Utau { .. } => tr("UTAU"),
            PresetVoice::Cloud(ref voice) => voice.provider.name().to_string(),
            // Translators: {} is a kind of voice, TI LPC; it changes speech live.
            PresetVoice::Classic(ref voice) if voice.is_live() => {
                tr("{}, live").replace("{}", voice.engine.name())
            }
            PresetVoice::Classic(ref voice) => voice.engine.name().to_string(),
            // Translators: a kind of voice: the user's own, with filters.
            PresetVoice::Microphone => tr("Your voice"),
        };
        let is_active = active.is_preset(&preset.id);
        let voice = ActiveVoice::Preset(preset.id.clone());
        grid.insert(
            &card(state, &voice, Some(preset), &preset.name, &kind, is_active),
            -1,
        );
    }
    grid.insert(&new_voice_card(), -1);
}

fn card(
    state: &State,
    voice: &ActiveVoice,
    preset: Option<&Preset>,
    name: &str,
    kind: &str,
    active: bool,
) -> gtk::FlowBoxChild {
    let avatar = adw::Avatar::builder()
        .size(CARD_AVATAR)
        .text(name)
        .show_initials(!voice.is_none())
        .build();
    if let Some(texture) = preset
        .and_then(|p| state.store.icon_path(p))
        .and_then(|path| crate::pictures::load(&path))
    {
        avatar.set_custom_image(Some(&texture));
    }

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    content.append(&avatar);
    content.append(
        &gtk::Label::builder()
            .label(name)
            .css_classes(["heading"])
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .margin_top(3)
            .build(),
    );
    content.append(
        &gtk::Label::builder()
            .label(kind)
            .css_classes(["caption", "dimmed"])
            .build(),
    );

    let button = gtk::Button::builder()
        .child(&content)
        .css_classes(if active {
            vec!["card", "preset-card", "active"]
        } else {
            vec!["card", "preset-card"]
        })
        .action_name("win.use-preset")
        .action_target(&voice.key().to_variant())
        .build();

    // Saved voices get a context menu (right-click or long press).
    if let Some(preset) = preset {
        let menu = gio::Menu::new();
        let target = preset.id.to_variant();
        let item = |label: &str, action: &str| {
            let item = gio::MenuItem::new(Some(label), None);
            item.set_action_and_target_value(Some(action), Some(&target));
            item
        };
        menu.append_item(&item(&tr("Edit…"), "win.edit-preset"));
        menu.append_item(&item(&tr("Change Picture…"), "win.preset-picture"));
        if preset.icon.is_some() {
            menu.append_item(&item(&tr("Remove Picture"), "win.preset-no-picture"));
        }
        menu.append_item(&item(&tr("Export…"), "win.export-preset"));
        menu.append_item(&item(&tr("Delete…"), "win.delete-preset"));

        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&button);
        popover.set_has_arrow(false);
        button.connect_destroy({
            let popover = popover.clone();
            move |_| popover.unparent()
        });

        let open = move |popover: &gtk::PopoverMenu, x: f64, y: f64| {
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.popup();
        };
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        click.connect_pressed({
            let popover = popover.clone();
            move |_, _, x, y| open(&popover, x, y)
        });
        button.add_controller(click);
        let press = gtk::GestureLongPress::builder().touch_only(true).build();
        press.connect_pressed({
            let popover = popover.clone();
            move |_, x, y| open(&popover, x, y)
        });
        button.add_controller(press);
    }

    gtk::FlowBoxChild::builder()
        .child(&button)
        .focusable(false)
        .build()
}

fn new_voice_card() -> gtk::FlowBoxChild {
    let icon = gtk::Image::builder()
        .icon_name("list-add-symbolic")
        .pixel_size(32)
        .width_request(CARD_AVATAR)
        .height_request(CARD_AVATAR)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();
    content.append(&icon);
    content.append(
        &gtk::Label::builder()
            .label(tr("New Voice"))
            .css_classes(["heading"])
            .build(),
    );
    let button = gtk::Button::builder()
        .child(&content)
        .css_classes(["card", "preset-card"])
        .action_name("win.new-voice")
        .build();
    gtk::FlowBoxChild::builder()
        .child(&button)
        .focusable(false)
        .build()
}

fn confirm_delete(state: &Rc<State>, id: &str) {
    let Some(preset) = state.presets.borrow().iter().find(|p| p.id == id).cloned() else {
        return;
    };
    let dialog = adw::AlertDialog::builder()
        // Translators: {} is the name of a voice.
        .heading(tr("Delete “{}”?").replace("{}", &preset.name))
        .body(tr("The voice and its sample will be permanently deleted"))
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("delete", &tr("Delete"))]);
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("delete"), {
        let state = state.clone();
        move |_, _| {
            if let Err(err) = state.store.delete(&preset.id) {
                log::error!("could not delete preset: {err:#}");
                state.toast(&tr("The voice could not be deleted"));
                return;
            }
            state.presets.replace(state.store.list());
            let was_active = state.active.borrow().is_preset(&preset.id);
            if was_active {
                activate_voice(&state, ActiveVoice::None);
            } else {
                rebuild(&state);
            }
        }
    });
    dialog.present(Some(&state.widgets.window));
}

/// A small dialog for a voice's name, speed and (for built-in voices)
/// speaker.
fn edit(state: &Rc<State>, id: &str) {
    let Some(preset) = state.presets.borrow().iter().find(|p| p.id == id).cloned() else {
        return;
    };
    let dialog = adw::Dialog::builder()
        .title(tr("Edit Voice"))
        .content_width(400)
        .build();

    let name = adw::EntryRow::builder()
        .title(tr("Name"))
        .text(&preset.name)
        .build();
    let speed = adw::SpinRow::with_range(0.5, 2.0, 0.05);
    speed.set_title(&tr("Speed"));
    speed.set_digits(2);
    speed.set_value(f64::from(preset.speed));
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    list.append(&name);
    let speaker = match preset.voice {
        PresetVoice::Builtin { speaker } => {
            let row = adw::SpinRow::with_range(1.0, 10.0, 1.0);
            row.set_title(&tr("Voice"));
            row.set_value(f64::from(speaker + 1));
            list.append(&row);
            Some(row)
        }
        _ => None,
    };
    // Classic voices can be pitched up or down.
    let classic_pitch = match preset.voice {
        PresetVoice::Classic(ref voice) => {
            let limit = f64::from(MAX_PITCH);
            let row = adw::SpinRow::with_range(-limit, limit, 1.0);
            row.set_title(&tr("Pitch"));
            row.set_subtitle(&if voice.is_live() {
                tr("Semitones above yours")
            } else {
                tr("Semitones above the voice’s own")
            });
            row.set_value(f64::from(voice.pitch));
            list.append(&row);
            Some(row)
        }
        _ => None,
    };
    let manner = match preset.voice {
        PresetVoice::Rvc {
            pitch, expression, ..
        }
        | PresetVoice::Utau { pitch, expression } => {
            let rows = manner_rows(pitch, expression);
            if matches!(preset.voice, PresetVoice::Utau { .. }) {
                rows.0.set_subtitle(&utau_pitch_hint());
            }
            list.append(&rows.0);
            list.append(&rows.1);
            Some(rows)
        }
        _ => None,
    };
    // Voices with no pitch of their own are moved after they speak.
    let plain_pitch = preset.has_pitch_setting().then(|| {
        let limit = f64::from(MAX_PITCH);
        let row = adw::SpinRow::with_range(-limit, limit, 1.0);
        row.set_title(&tr("Pitch"));
        row.set_subtitle(&tr("Semitones higher or lower"));
        row.set_value(f64::from(preset.pitch));
        list.append(&row);
        row
    });
    // More of how an RVC voice sounds, in a list of its own.
    let sound = match preset.voice {
        PresetVoice::Rvc { tuning, .. } => {
            let rows = TuningRows::new(tuning, state.store.has_index(&preset.id));
            if let Some((pitch, _)) = &manner {
                rows.follow_pitch_row(pitch);
            }
            Some(rows)
        }
        _ => None,
    };
    if let PresetVoice::Cloud(ref voice) = preset.voice {
        let provider = voice.provider;
        let row = adw::ActionRow::builder()
            .title(tr("Account"))
            // Translators: {} is the name of a service, such as ElevenLabs.
            .subtitle(tr("The key for {}").replace("{}", provider.name()))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        row.connect_activated({
            let state = state.clone();
            move |_| {
                let again = state.clone();
                crate::online_voice::edit_key(&state, provider, move || {
                    crate::window::reapply_voice(&again);
                });
            }
        });
        list.append(&row);
    }
    // Only worth asking where there is a choice.
    let engine = (preset.voice == PresetVoice::Cloned
        && voice_installed(&models_dir(), VoiceModel::Qwen))
    .then(|| {
        let row = adw::ComboRow::builder()
            .title(tr("Made By"))
            .subtitle(tr(
                "Qwen3-TTS sounds more natural, but always speaks at its own speed",
            ))
            .model(&gtk::StringList::new(&[
                &tr("Automatic"),
                &tr("Graphics Card (Qwen3-TTS)"),
                &tr("Processor (ZipVoice)"),
            ]))
            .selected(match preset.engine {
                CloneEngine::Automatic => 0,
                CloneEngine::Graphics => 1,
                CloneEngine::Processor => 2,
            })
            .build();
        // The speed only applies to the processor's voice.
        let speed = speed.clone();
        speed.set_sensitive(row.selected() == 2);
        row.connect_selected_notify(move |row| speed.set_sensitive(row.selected() == 2));
        list.append(&row);
        row
    });
    if !preset.is_live() && preset.voice != PresetVoice::Microphone {
        list.append(&speed);
    }
    // Voices that speak words can speak them in another language.
    let translate = (!preset.is_live() && preset.voice != PresetVoice::Microphone).then(|| {
        let rows = crate::translate_ui::TranslateRows::new(state, &preset);
        rows.append_to(&list);
        rows
    });
    let (filters, filter_ids) =
        crate::filter_profiles_ui::chooser_row(state, preset.filters.as_deref());
    list.append(&filters);

    let save = gtk::Button::builder()
        .label(tr("Save"))
        .css_classes(["suggested-action"])
        .build();
    name.connect_changed({
        let save = save.clone();
        move |name| save.set_sensitive(!name.text().trim().is_empty())
    });
    let header = adw::HeaderBar::new();
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&list);
    if let Some(rows) = &sound {
        list.set_margin_bottom(12);
        content.append(&rows.list);
    }
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&content)
        .build();
    toolbar.set_content(Some(&scroller));
    dialog.set_child(Some(&toolbar));

    save.connect_clicked({
        let (state, dialog) = (state.clone(), dialog.clone());
        move |_| {
            let mut edited = preset.clone();
            edited.name = name.text().trim().to_string();
            edited.speed = speed.value() as f32;
            if let Some(row) = &engine {
                edited.engine = match row.selected() {
                    1 => CloneEngine::Graphics,
                    2 => CloneEngine::Processor,
                    _ => CloneEngine::Automatic,
                };
            }
            if let Some(row) = &speaker {
                edited.voice = PresetVoice::Builtin {
                    speaker: row.value() as i32 - 1,
                };
            }
            if let (Some(row), PresetVoice::Classic(voice)) = (&classic_pitch, &mut edited.voice) {
                voice.pitch = row.value() as f32;
            }
            if let Some(row) = &plain_pitch {
                edited.pitch = row.value() as f32;
            }
            if let Some((pitch, expression)) = &manner {
                let (pitch, expression) = (pitch.value() as f32, expression.value() as f32);
                edited.voice = match edited.voice {
                    PresetVoice::Utau { .. } => PresetVoice::Utau { pitch, expression },
                    _ => PresetVoice::Rvc {
                        pitch,
                        expression,
                        tuning: sound.as_ref().map(TuningRows::tuning).unwrap_or_default(),
                    },
                };
            }
            edited.filters = crate::filter_profiles_ui::chosen(&filters, &filter_ids);
            if let Some(rows) = &translate {
                edited.translate = rows.read();
            }
            if let Err(err) = state.store.save(&edited) {
                log::error!("could not save the voice: {err:#}");
                state.toast(&tr("The voice could not be saved"));
                return;
            }
            state.presets.replace(state.store.list());
            // Apply the change right away if this voice is in use.
            if state.active.borrow().is_preset(&edited.id) {
                crate::filter_profiles_ui::follow_voice(&state);
                if edited.voice != PresetVoice::Microphone {
                    crate::window::reapply_voice(&state);
                }
            }
            rebuild(&state);
            refresh(&state);
            dialog.close();
        }
    });
    dialog.present(Some(&state.widgets.window));
}

/// The rows for [`RvcTuning`], in a list of their own.
struct TuningRows {
    list: gtk::ListBox,
    automatic: adw::SwitchRow,
    target: adw::SpinRow,
    index: adw::SpinRow,
    protect: adw::SpinRow,
    volume: adw::SpinRow,
}

impl TuningRows {
    fn new(tuning: RvcTuning, has_index: bool) -> Self {
        let percent = |title: String, subtitle: String, value: f32| {
            let row = adw::SpinRow::with_range(0.0, 100.0, 5.0);
            row.set_title(&title);
            row.set_subtitle(&subtitle);
            row.set_value((f64::from(value) * 100.0).round());
            row
        };
        let automatic = adw::SwitchRow::builder()
            .title(tr("Automatic Pitch"))
            .subtitle(tr("Moves your usual pitch to the target, whoever speaks"))
            .active(tuning.automatic)
            .build();
        let (low, high) = TARGET_RANGE;
        let target = adw::SpinRow::with_range(f64::from(low), f64::from(high), 5.0);
        target.set_title(&tr("Target Pitch (Hz)"));
        target.set_subtitle(&tr("About 110 for a deep voice, 220 for a high one"));
        target.set_value(f64::from(tuning.target).round());
        automatic
            .bind_property("active", &target, "sensitive")
            .sync_create()
            .build();
        let index = percent(
            // Translators: % is for the percent the row is set in.
            tr("Index Strength (%)"),
            if has_index {
                tr("How much the voice’s index shapes the sound. More sounds closer to the voice, less is clearer")
            } else {
                tr("This voice has no index")
            },
            tuning.index,
        );
        index.set_sensitive(has_index);
        let protect = percent(
            tr("Consonant Protection (%)"),
            tr("Keeps sounds like s, f and t clear by using less of the index for them"),
            tuning.protect,
        );
        protect.set_sensitive(has_index);
        let volume = percent(
            tr("Follow My Volume (%)"),
            tr("How much the voice gets louder and quieter as you do"),
            tuning.volume,
        );
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        for row in [
            automatic.upcast_ref::<gtk::Widget>(),
            target.upcast_ref(),
            index.upcast_ref(),
            protect.upcast_ref(),
            volume.upcast_ref(),
        ] {
            list.append(row);
        }
        Self {
            list,
            automatic,
            target,
            index,
            protect,
            volume,
        }
    }

    /// Makes the Pitch row say what it is added to.
    fn follow_pitch_row(&self, pitch: &adw::SpinRow) {
        let manual = pitch.subtitle().map(|s| s.to_string()).unwrap_or_default();
        let set = {
            let pitch = pitch.clone();
            move |automatic: bool| {
                pitch.set_subtitle(&if automatic {
                    tr("Semitones above the target pitch")
                } else {
                    manual.clone()
                });
            }
        };
        set(self.automatic.is_active());
        self.automatic
            .connect_active_notify(move |row| set(row.is_active()));
    }

    fn tuning(&self) -> RvcTuning {
        RvcTuning {
            automatic: self.automatic.is_active(),
            target: self.target.value() as f32,
            index: self.index.value() as f32 / 100.0,
            protect: self.protect.value() as f32 / 100.0,
            volume: self.volume.value() as f32 / 100.0,
        }
        .clamped()
    }
}

/// How an RVC voice follows the speaker: pitch and expression.
/// What the Pitch row means for a UTAU voice.
pub fn utau_pitch_hint() -> String {
    tr("Semitones above the voicebank’s own voice")
}

pub fn manner_rows(pitch: f32, expression: f32) -> (adw::SpinRow, adw::SpinRow) {
    let limit = f64::from(MAX_PITCH);
    let pitch_row = adw::SpinRow::with_range(-limit, limit, 1.0);
    pitch_row.set_title(&tr("Pitch"));
    pitch_row.set_subtitle(&tr(
        "Semitones. Try 12 if the voice is much higher than yours, or −12 if it is much lower",
    ));
    pitch_row.set_value(f64::from(pitch));
    let (low, high) = EXPRESSION_RANGE;
    let expression_row = adw::SpinRow::with_range(f64::from(low), f64::from(high), 0.1);
    expression_row.set_digits(1);
    expression_row.set_title(&tr("Expression"));
    expression_row.set_subtitle(&tr(
        "How much the pitch moves. 1 is as you speak, more is livelier",
    ));
    // Not 1.600000023841858.
    expression_row.set_value((f64::from(expression) * 10.0).round() / 10.0);
    (pitch_row, expression_row)
}

fn voice_file_filter() -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("Transmogrify voices")));
    filter.add_suffix(EXPORT_EXTENSION);
    filter
}

fn export(state: &Rc<State>, id: &str) {
    let Some(preset) = state.presets.borrow().iter().find(|p| p.id == id).cloned() else {
        return;
    };
    let dialog = gtk::FileDialog::builder()
        .title(tr("Export Voice"))
        .initial_name(format!("{}.{EXPORT_EXTENSION}", preset.name))
        .default_filter(&voice_file_filter())
        .build();
    dialog.save(Some(&state.widgets.window), gio::Cancellable::NONE, {
        let state = state.clone();
        move |result| {
            let Some(path) = result.ok().and_then(|file| file.path()) else {
                return;
            };
            match state.store.export(&preset, &path) {
                Ok(()) => state.toast(&tr("Voice exported")),
                Err(err) => {
                    log::error!("could not export the voice: {err:#}");
                    state.toast(&tr("The voice could not be exported"));
                }
            }
        }
    });
}

fn choose_import(state: &Rc<State>) {
    let dialog = gtk::FileDialog::builder()
        .title(tr("Import Voice"))
        .default_filter(&voice_file_filter())
        .build();
    dialog.open(Some(&state.widgets.window), gio::Cancellable::NONE, {
        let state = state.clone();
        move |result| {
            if let Some(path) = result.ok().and_then(|file| file.path()) {
                confirm_import(&state, &path);
            }
        }
    });
}

/// Shows what a voice file contains and adds it if the user agrees.
pub fn confirm_import(state: &Rc<State>, path: &std::path::Path) {
    let preset = match PresetStore::inspect(path) {
        Ok(preset) => preset,
        Err(err) => {
            log::warn!("could not read {}: {err:#}", path.display());
            state.toast(&tr("That file is not a Transmogrify voice"));
            return;
        }
    };
    let body = match preset.voice {
        PresetVoice::Cloned | PresetVoice::Rvc { .. } => tr("This voice imitates a recording of a person. Only add voices you have permission to use"),
        PresetVoice::Builtin { .. } => tr("This voice uses one of the built-in speakers"),
        // Translators: {} is the name of a service, such as ElevenLabs.
        PresetVoice::Cloud(ref voice) => tr("This voice speaks through {}, with your own key. What you say is sent there").replace("{}", voice.provider.name()),
        PresetVoice::Classic(_) => tr("This voice is made on your computer, with nothing to download"),
        PresetVoice::Microphone => tr("This is your own voice, with filters of your choice"),
        PresetVoice::Utau { .. } => tr("This voice sings with a UTAU or DiffSinger voicebank. Check that its terms allow how you will use it"),
    };
    let dialog = adw::AlertDialog::builder()
        // Translators: {} is the name of a voice.
        .heading(tr("Add “{}”?").replace("{}", &preset.name))
        .body(body)
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("add", &tr("Add"))]);
    dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("add"));
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("add"), {
        let state = state.clone();
        let path = path.to_path_buf();
        move |_, _| match state.store.import(&path) {
            Ok(_) => {
                state.presets.replace(state.store.list());
                rebuild(&state);
                state.widgets.stack.set_visible_child_name("presets");
                state.toast(&tr("Voice added"));
            }
            Err(err) => {
                log::error!("could not import the voice: {err:#}");
                state.toast(&tr("The voice could not be added"));
            }
        }
    });
    dialog.present(Some(&state.widgets.window));
}

fn choose_picture(state: &Rc<State>, id: String) {
    let dialog = gtk::FileDialog::builder()
        .title(tr("Choose a Picture"))
        .default_filter(&image_filter())
        .build();
    dialog.open(Some(&state.widgets.window), gio::Cancellable::NONE, {
        let state = state.clone();
        move |result| {
            if let Some(path) = result.ok().and_then(|file| file.path()) {
                set_picture(&state, &id, Some(&path));
            }
        }
    });
}

fn set_picture(state: &State, id: &str, picture: Option<&std::path::Path>) {
    let Some(mut preset) = state.presets.borrow().iter().find(|p| p.id == id).cloned() else {
        return;
    };
    if let Err(err) = state.store.set_icon(&mut preset, picture) {
        log::warn!("could not change the picture: {err:#}");
        state.toast(&tr("That picture could not be used"));
        return;
    }
    state.presets.replace(state.store.list());
    rebuild(state);
    refresh(state);
}

pub fn image_filter() -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("Pictures")));
    for mime in ["image/png", "image/jpeg", "image/webp", "image/svg+xml"] {
        filter.add_mime_type(mime);
    }
    filter
}
