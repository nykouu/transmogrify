//! The Sounds view: a soundboard and background music, both mixed into the
//! virtual microphone.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use transmogrify_core::audio::AudioEngine;
use transmogrify_core::sounds::{self, SoundCommand, SoundEvent};

use crate::i18n::tr;
use crate::processing_view::slider_row;
use crate::window::State;

pub struct SoundsView {
    pub page: gtk::ScrolledWindow,
    music: adw::ActionRow,
    play_music: gtk::Button,
    remove_music: gtk::Button,
    loop_music: adw::SwitchRow,
    music_volume: gtk::Scale,
    grid: gtk::FlowBox,
    empty: gtk::Label,
    stop: gtk::Button,
    volume: gtk::Scale,
    hear: adw::SwitchRow,
    pads: RefCell<HashMap<u32, gtk::Button>>,
    music_playing: Cell<bool>,
    save_timer: RefCell<Option<glib::SourceId>>,
}

impl SoundsView {
    pub fn new() -> Self {
        // ── Music ─────────────────────────────────────────────────────────
        let remove_music = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text(tr("Remove Music"))
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .build();
        let choose = gtk::Button::builder()
            .label(tr("Choose…"))
            .action_name("win.choose-music")
            .valign(gtk::Align::Center)
            .build();
        let play_music = gtk::Button::builder()
            .icon_name("media-playback-start-symbolic")
            .css_classes(["circular", "suggested-action"])
            .valign(gtk::Align::Center)
            .build();
        let music = adw::ActionRow::builder().title_lines(1).build();
        music.add_prefix(&play_music);
        music.add_suffix(&remove_music);
        music.add_suffix(&choose);
        let loop_music = adw::SwitchRow::builder()
            .title(tr("Loop"))
            .subtitle(tr("Starts over at the end"))
            .build();
        let (music_volume_row, music_volume) = volume_row(&tr("Volume"));
        let music_group = adw::PreferencesGroup::builder()
            .title(tr("Background Music"))
            .description(tr("Plays under your voice"))
            .build();
        music_group.add(&music);
        music_group.add(&loop_music);
        music_group.add(&music_volume_row);

        // ── Sounds ────────────────────────────────────────────────────────
        let stop = gtk::Button::builder()
            .label(tr("Stop All"))
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .build();
        let add = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label(tr("Add"))
                    .build(),
            )
            .css_classes(["flat"])
            .action_name("win.add-sound")
            .valign(gtk::Align::Center)
            .build();
        let buttons = gtk::Box::builder().spacing(6).build();
        buttons.append(&stop);
        buttons.append(&add);
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(4)
            .column_spacing(12)
            .row_spacing(12)
            .build();
        let empty = gtk::Label::builder()
            .label(tr("No sounds yet. Add some, or drop audio files here"))
            .css_classes(["dimmed"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_top(18)
            .margin_bottom(18)
            .build();
        let sounds_group = adw::PreferencesGroup::builder()
            .title(tr("Soundboard"))
            .description(tr("Click a sound to play it, and again to stop it"))
            .header_suffix(&buttons)
            .build();
        sounds_group.add(&grid);
        sounds_group.add(&empty);

        let (volume_row, volume) = volume_row(&tr("Soundboard Volume"));
        let hear = adw::SwitchRow::builder()
            .title(tr("Hear Them Yourself"))
            .subtitle(tr(
                "Plays sounds and music on your speakers too. Best with headphones",
            ))
            .build();
        let options = adw::PreferencesGroup::new();
        options.add(&volume_row);
        options.add(&hear);

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(24)
            .margin_top(18)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        column.append(&sounds_group);
        column.append(&options);
        column.append(&music_group);
        let page = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(
                &adw::Clamp::builder()
                    .maximum_size(600)
                    .child(&column)
                    .build(),
            )
            .build();
        Self {
            page,
            music,
            play_music,
            remove_music,
            loop_music,
            music_volume,
            grid,
            empty,
            stop,
            volume,
            hear,
            pads: RefCell::default(),
            music_playing: Cell::new(false),
            save_timer: RefCell::default(),
        }
    }
}

/// A volume slider in percent.
fn volume_row(title: &str) -> (adw::ActionRow, gtk::Scale) {
    let (row, scale, value) = slider_row(title, "");
    scale.set_range(0.0, 100.0);
    scale.set_increments(1.0, 10.0);
    scale.connect_value_changed(move |scale| {
        value.set_label(&format!("{:.0} %", scale.value()));
    });
    (row, scale)
}

fn command(state: &State, command: SoundCommand) {
    if let Some(engine) = state.engine.borrow().as_ref() {
        engine.sound_command(command);
    }
}

/// Connects the controls and shows the saved soundboard.
pub fn connect(state: &Rc<State>) {
    let view = &state.sounds_view;
    {
        let board = state.sounds.borrow();
        view.loop_music.set_active(board.loop_music);
        view.hear.set_active(board.hear);
        view.music_volume
            .set_value(f64::from(board.music_volume) * 100.0);
        view.volume.set_value(f64::from(board.volume) * 100.0);
    }

    let weak = Rc::downgrade(state);
    view.loop_music.connect_active_notify({
        let weak = weak.clone();
        move |row| {
            if let Some(state) = weak.upgrade() {
                state.sounds.borrow_mut().loop_music = row.is_active();
                command(&state, SoundCommand::LoopMusic(row.is_active()));
                save_soon(&state);
            }
        }
    });
    view.hear.connect_active_notify({
        let weak = weak.clone();
        move |row| {
            if let Some(state) = weak.upgrade() {
                state.sounds.borrow_mut().hear = row.is_active();
                if let Some(engine) = state.engine.borrow().as_ref() {
                    engine.set_hear_sounds(row.is_active());
                }
                save_soon(&state);
            }
        }
    });
    view.music_volume.connect_value_changed({
        let weak = weak.clone();
        move |scale| {
            if let Some(state) = weak.upgrade() {
                let volume = scale.value() as f32 / 100.0;
                state.sounds.borrow_mut().music_volume = volume;
                command(&state, SoundCommand::MusicVolume(volume));
                save_soon(&state);
            }
        }
    });
    view.volume.connect_value_changed({
        let weak = weak.clone();
        move |scale| {
            if let Some(state) = weak.upgrade() {
                let volume = scale.value() as f32 / 100.0;
                state.sounds.borrow_mut().volume = volume;
                command(&state, SoundCommand::Volume(volume));
                save_soon(&state);
            }
        }
    });
    view.play_music.connect_clicked({
        let weak = weak.clone();
        move |_| {
            if let Some(state) = weak.upgrade() {
                set_music_playing(&state, None);
            }
        }
    });
    view.remove_music.connect_clicked({
        let weak = weak.clone();
        move |_| {
            if let Some(state) = weak.upgrade() {
                command(&state, SoundCommand::StopMusic);
                state.sounds_view.music_playing.set(false);
                state.sounds.borrow_mut().set_music(None);
                state.sounds.borrow().save();
                show_music(&state);
            }
        }
    });
    view.stop.connect_clicked({
        let weak = weak.clone();
        move |_| {
            if let Some(state) = weak.upgrade() {
                command(&state, SoundCommand::StopSounds);
            }
        }
    });

    let action = |name: &str, run: fn(&Rc<State>)| {
        let action = gio::SimpleAction::new(name, None);
        let weak = weak.clone();
        action.connect_activate(move |_, _| {
            if let Some(state) = weak.upgrade() {
                run(&state);
            }
        });
        state.widgets.window.add_action(&action);
    };
    action("add-sound", |state| choose(state, false));
    action("choose-music", |state| choose(state, true));

    let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop.connect_drop(move |_, value, _, _| {
        let (Some(state), Ok(files)) = (weak.upgrade(), value.get::<gdk::FileList>()) else {
            return false;
        };
        let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
        let any = !paths.is_empty();
        add(&state, paths, false);
        any
    });
    view.page.add_controller(drop);

    if let Some(engine) = state.engine.borrow().as_ref() {
        configure(state, engine);
    }
    show_music(state);
    rebuild(state);
}

/// Tells a newly started engine about the settings. Nothing plays in it yet.
pub fn configure(state: &State, engine: &AudioEngine) {
    let board = state.sounds.borrow();
    engine.set_hear_sounds(board.hear);
    for command in [
        SoundCommand::Volume(board.volume),
        SoundCommand::MusicVolume(board.music_volume),
        SoundCommand::LoopMusic(board.loop_music),
    ] {
        engine.sound_command(command);
    }
    drop(board);
    state.sounds_view.music_playing.set(false);
    show_music(state);
    let playing: Vec<u32> = state.playing_sounds.borrow_mut().drain().collect();
    for id in playing {
        show_playing(state, id);
    }
}

fn save_soon(state: &Rc<State>) {
    let timer = glib::timeout_add_local_once(Duration::from_millis(700), {
        let state = Rc::downgrade(state);
        move || {
            if let Some(state) = state.upgrade() {
                state.sounds_view.save_timer.replace(None);
                state.sounds.borrow().save();
            }
        }
    });
    if let Some(old) = state.sounds_view.save_timer.replace(Some(timer)) {
        old.remove();
    }
}

// ── Playing ─────────────────────────────────────────────────────────────────

/// Plays a sound, or stops it if it is playing.
pub fn toggle_sound(state: &State, id: u32) {
    if state.playing_sounds.borrow().contains(&id) {
        command(state, SoundCommand::Stop(id));
        return;
    }
    let (path, volume) = {
        let board = state.sounds.borrow();
        let Some(sound) = board.sounds.iter().find(|s| s.id == id) else {
            return;
        };
        (board.sound_path(id), sound.volume)
    };
    let Some(path) = path.filter(|_| state.engine.borrow().is_some()) else {
        return;
    };
    command(state, SoundCommand::Play { id, path, volume });
    state.playing_sounds.borrow_mut().insert(id);
    show_playing(state, id);
}

pub fn stop_sounds(state: &State) {
    command(state, SoundCommand::StopSounds);
}

/// Plays or pauses the music; `None` toggles.
pub fn set_music_playing(state: &State, playing: Option<bool>) {
    let playing = playing.unwrap_or(!state.sounds_view.music_playing.get());
    let path = state.sounds.borrow().music_path();
    let Some(path) = path.filter(|_| state.engine.borrow().is_some()) else {
        return;
    };
    command(
        state,
        if playing {
            SoundCommand::PlayMusic(path)
        } else {
            SoundCommand::PauseMusic
        },
    );
    state.sounds_view.music_playing.set(playing);
    show_music(state);
}

/// Applies what the audio side reports. Called about 30 times a second.
pub fn tick(state: &State) {
    let mut events = Vec::new();
    if let Some(engine) = state.engine.borrow().as_ref() {
        while let Some(event) = engine.poll_sound_event() {
            events.push(event);
        }
    }
    for event in events {
        match event {
            SoundEvent::Stopped(id) => {
                state.playing_sounds.borrow_mut().remove(&id);
                show_playing(state, id);
            }
            SoundEvent::MusicEnded => {
                state.sounds_view.music_playing.set(false);
                show_music(state);
            }
            // The details are in the log.
            SoundEvent::Failed(id, _) => {
                let name = {
                    let board = state.sounds.borrow();
                    match id {
                        Some(id) => board
                            .sounds
                            .iter()
                            .find(|s| s.id == id)
                            .map(|s| s.name.clone()),
                        None => board.music.as_ref().map(|m| m.name.clone()),
                    }
                };
                match id {
                    Some(id) => {
                        state.playing_sounds.borrow_mut().remove(&id);
                        show_playing(state, id);
                    }
                    None => {
                        state.sounds_view.music_playing.set(false);
                        show_music(state);
                    }
                }
                // Translators: {} is the name of a sound or file.
                state.toast(&tr("“{}” cannot be played").replace("{}", &name.unwrap_or_default()));
            }
        }
    }
}

// ── Showing ─────────────────────────────────────────────────────────────────

fn show_music(state: &State) {
    let view = &state.sounds_view;
    let board = state.sounds.borrow();
    let playing = view.music_playing.get();
    match &board.music {
        Some(music) => {
            view.music.set_title(&glib::markup_escape_text(&music.name));
            view.music.set_subtitle(&if playing {
                tr("Playing")
            } else {
                String::new()
            });
        }
        None => {
            view.music.set_title(&tr("No Music"));
            view.music.set_subtitle(&tr("Choose an audio file"));
        }
    }
    view.play_music.set_sensitive(board.music.is_some());
    view.play_music.set_icon_name(if playing {
        "media-playback-pause-symbolic"
    } else {
        "media-playback-start-symbolic"
    });
    let tip = if playing { tr("Pause") } else { tr("Play") };
    view.play_music.set_tooltip_text(Some(&tip));
    view.remove_music.set_visible(board.music.is_some());
}

fn show_playing(state: &State, id: u32) {
    let playing = state.playing_sounds.borrow();
    if let Some(pad) = state.sounds_view.pads.borrow().get(&id) {
        if playing.contains(&id) {
            pad.add_css_class("active");
        } else {
            pad.remove_css_class("active");
        }
    }
    state.sounds_view.stop.set_sensitive(!playing.is_empty());
}

fn rebuild(state: &Rc<State>) {
    let view = &state.sounds_view;
    view.grid.remove_all();
    view.pads.borrow_mut().clear();
    let entries: Vec<(u32, String)> = state
        .sounds
        .borrow()
        .sounds
        .iter()
        .map(|s| (s.id, s.name.clone()))
        .collect();
    view.empty.set_visible(entries.is_empty());
    view.grid.set_visible(!entries.is_empty());
    for (id, name) in entries {
        let pad = pad(state, id, &name);
        view.grid.insert(
            &gtk::FlowBoxChild::builder()
                .child(&pad)
                .focusable(false)
                .build(),
            -1,
        );
        view.pads.borrow_mut().insert(id, pad);
        show_playing(state, id);
    }
    view.stop
        .set_sensitive(!state.playing_sounds.borrow().is_empty());
}

fn pad(state: &Rc<State>, id: u32, name: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .child(
            &gtk::Label::builder()
                .label(name)
                .css_classes(["heading"])
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(12)
                .build(),
        )
        .css_classes(["card", "sound-pad"])
        .build();
    button.connect_clicked({
        let state = Rc::downgrade(state);
        move |_| {
            if let Some(state) = state.upgrade() {
                toggle_sound(&state, id);
            }
        }
    });

    let actions = gio::SimpleActionGroup::new();
    let add = |name: &str, run: fn(&Rc<State>, u32)| {
        let action = gio::SimpleAction::new(name, None);
        let state = Rc::downgrade(state);
        action.connect_activate(move |_, _| {
            // Wait for the menu to close: its button may be replaced.
            let state = state.clone();
            glib::idle_add_local_once(move || {
                if let Some(state) = state.upgrade() {
                    run(&state, id);
                }
            });
        });
        actions.add_action(&action);
    };
    add("edit", edit);
    add("remove", remove);
    let menu = gio::Menu::new();
    menu.append(Some(&tr("Edit…")), Some("sound.edit"));
    menu.append(Some(&tr("Remove")), Some("sound.remove"));
    button.insert_action_group("sound", Some(&actions));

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
    press.connect_pressed(move |_, x, y| open(&popover, x, y));
    button.add_controller(press);
    button
}

// ── Adding and changing ─────────────────────────────────────────────────────

fn choose(state: &Rc<State>, music: bool) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("Audio files")));
    for extension in sounds::EXTENSIONS {
        filter.add_suffix(extension);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(if music {
            tr("Choose Music")
        } else {
            tr("Add Sounds")
        })
        .filters(&filters)
        .build();
    let window = state.widgets.window.clone();
    let state = state.clone();
    if music {
        dialog.open(Some(&window), gio::Cancellable::NONE, move |file| {
            if let Some(path) = file.ok().and_then(|f| f.path()) {
                add(&state, vec![path], true);
            }
        });
    } else {
        dialog.open_multiple(Some(&window), gio::Cancellable::NONE, move |files| {
            let Ok(files) = files else {
                return;
            };
            let paths = (0..files.n_items())
                .filter_map(|i| files.item(i).and_downcast::<gio::File>()?.path())
                .collect();
            add(&state, paths, false);
        });
    }
}

/// Copies files into the soundboard, without blocking the window.
pub fn add(state: &Rc<State>, paths: Vec<PathBuf>, music: bool) {
    let dir = state.sounds.borrow().dir().to_path_buf();
    let state = state.clone();
    glib::spawn_future_local(async move {
        for path in paths {
            let copied = gio::spawn_blocking({
                let (dir, path) = (dir.clone(), path.clone());
                move || sounds::import(&dir, &path)
            })
            .await;
            match copied {
                Ok(Ok(file)) if music => {
                    let was_playing = state.sounds_view.music_playing.get();
                    command(&state, SoundCommand::StopMusic);
                    state.sounds_view.music_playing.set(false);
                    state.sounds.borrow_mut().set_music(Some(file));
                    if was_playing {
                        set_music_playing(&state, Some(true));
                    }
                    show_music(&state);
                }
                Ok(Ok(file)) => {
                    state.sounds.borrow_mut().add(file);
                    rebuild(&state);
                }
                failed => {
                    if let Ok(Err(err)) = failed {
                        log::warn!("cannot add {}: {err:#}", path.display());
                    }
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    state.toast(&tr("“{}” cannot be played").replace("{}", &name));
                }
            }
        }
        state.sounds.borrow().save();
    });
}

fn remove(state: &Rc<State>, id: u32) {
    command(state, SoundCommand::Stop(id));
    state.playing_sounds.borrow_mut().remove(&id);
    state.sounds.borrow_mut().remove(id);
    state.sounds.borrow().save();
    rebuild(state);
}

/// A small dialog for a sound's name and volume.
fn edit(state: &Rc<State>, id: u32) {
    let Some(sound) = state
        .sounds
        .borrow()
        .sounds
        .iter()
        .find(|s| s.id == id)
        .cloned()
    else {
        return;
    };
    let name = adw::EntryRow::builder()
        .title(tr("Name"))
        .text(&sound.name)
        .build();
    let (volume_row, volume) = volume_row(&tr("Volume"));
    volume.set_value(f64::from(sound.volume) * 100.0);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    list.append(&name);
    list.append(&volume_row);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&list));
    let dialog = adw::Dialog::builder()
        .title(tr("Edit Sound"))
        .content_width(420)
        .child(&toolbar)
        .build();
    // Heard right away if the sound is playing.
    volume.connect_value_changed({
        let state = Rc::downgrade(state);
        move |scale| {
            if let Some(state) = state.upgrade() {
                let volume = scale.value() as f32 / 100.0;
                if let Some(sound) = state.sounds.borrow_mut().sound_mut(id) {
                    sound.volume = volume;
                }
                command(&state, SoundCommand::SoundVolume(id, volume));
            }
        }
    });
    dialog.connect_closed({
        let state = Rc::downgrade(state);
        move |_| {
            let Some(state) = state.upgrade() else {
                return;
            };
            let text = name.text().trim().to_string();
            if let Some(sound) = state.sounds.borrow_mut().sound_mut(id) {
                if !text.is_empty() {
                    sound.name = text;
                }
            }
            state.sounds.borrow().save();
            rebuild(&state);
        }
    });
    dialog.present(Some(&state.widgets.window));
}
