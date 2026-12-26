//! The New Voice dialog: choose a method, provide the input, preview, save.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use transmogrify_core::classic::{ClassicVoice, Engine};
use transmogrify_core::diffsinger::vocoders::{self, MissingVocoder, VOCODERS_PAGE};
use transmogrify_core::models::{models_dir, stt_installed, voice_installed};
use transmogrify_core::pipeline::VoiceSelection;
use transmogrify_core::presets::{
    ActiveVoice, CloneEngine, NewVoice, DEFAULT_EXPRESSION, DEFAULT_UTAU_EXPRESSION,
};
use transmogrify_core::tts::{ReferenceClip, VoiceModel, VoiceParams};
use transmogrify_core::{rvc, utau};
use transmogrify_core::{wav, SAMPLE_RATE};

use crate::i18n::tr;
use crate::presets_view::{self, image_filter, manner_rows, utau_pitch_hint};
use crate::window::{activate_voice, end_preview, preview, State};

/// Supertonic ships ten speakers.
const BUILTIN_SPEAKERS: i32 = 10;
/// The recorder keeps at most this much.
const MAX_RECORDING: Duration = Duration::from_secs(30);

/// What the user has put together so far.
#[derive(Default)]
pub(crate) struct Draft {
    sample: RefCell<Option<wav::Audio>>,
    pub(crate) picture: RefCell<Option<PathBuf>>,
    recording_since: Cell<Option<Instant>>,
}

pub fn present(state: &Rc<State>) {
    let dialog = adw::Dialog::builder()
        .title(tr("New Voice"))
        .content_width(440)
        .content_height(600)
        .build();
    let nav = adw::NavigationView::new();
    dialog.set_child(Some(&nav));
    dialog.connect_closed({
        let state = state.clone();
        move |_| end_preview(&state)
    });
    let draft = Rc::new(Draft::default());

    let root = models_dir();
    let can_clone =
        voice_installed(&root, VoiceModel::Zip) || voice_installed(&root, VoiceModel::Qwen);
    let can_builtin = voice_installed(&root, VoiceModel::Supertonic);

    // ── Step 1: choose a method ───────────────────────────────────────────
    let methods = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let method_row = |title: String, subtitle: String, icon: &str, tag: &str| {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .activatable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(icon));
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let nav = nav.clone();
        let tag = tag.to_string();
        row.connect_activated(move |_| nav.push_by_tag(&tag));
        row
    };
    // Methods the installed models cannot do are left out.
    if can_clone {
        methods.append(&method_row(
            tr("From a Recording"),
            tr("Upload or record about ten seconds of clean English speech"),
            "audio-input-microphone-symbolic",
            "recording",
        ));
    }
    if can_builtin {
        methods.append(&method_row(
            tr("Built-In Voice"),
            tr("Ten ready-made voices"),
            "view-grid-symbolic",
            "builtin",
        ));
    }

    methods.append(&method_row(
        tr("Your Own Voice"),
        tr("Your microphone with filters of its own, to switch between them like voices"),
        "audio-input-microphone-symbolic",
        "own",
    ));
    methods.append(&method_row(
        tr("Classic Voice"),
        tr("Retro computer voices in the manner of DECtalk and MacinTalk. Nothing to download"),
        "computer-symbolic",
        "classic",
    ));

    // The others lead to a download first.
    let download_row = |title: String, subtitle: String, icon: &str, action: &'static str| {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .activatable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(icon));
        row.add_suffix(&gtk::Image::from_icon_name("folder-download-symbolic"));
        let (dialog, window) = (dialog.downgrade(), state.widgets.window.downgrade());
        row.connect_activated(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
            if let Some(window) = window.upgrade() {
                let _ = WidgetExt::activate_action(&window, action, None);
            }
        });
        row
    };
    if !can_clone && !can_builtin {
        methods.append(&download_row(
            tr("From a Recording, or Built In"),
            tr("Voices that repeat what you say. Needs a download"),
            "audio-input-microphone-symbolic",
            "win.download-models",
        ));
    }
    let rvc_title = tr("RVC Voice");
    if rvc::installed(&root) {
        methods.append(&method_row(
            rvc_title,
            tr("A .pth file. Changes your voice while you speak, with little delay"),
            "document-open-symbolic",
            "rvc",
        ));
    } else {
        methods.append(&download_row(
            rvc_title,
            tr("Changes your voice while you speak. Needs a graphics card and a download"),
            "document-open-symbolic",
            "win.download-rvc",
        ));
    }
    methods.append(&method_row(
        tr("Online Voice"),
        tr("ElevenLabs, Azure, Polly, Google, Uberduck or TikTok. Needs your own key"),
        "network-workgroup-symbolic",
        "online",
    ));
    let utau_title = tr("UTAU Voicebank");
    if stt_installed(&root) && voice_installed(&root, VoiceModel::Utau) {
        methods.append(&method_row(
            utau_title,
            tr("Sings what you say, following the melody of your voice. UTAU or DiffSinger"),
            "audio-x-generic-symbolic",
            "utau",
        ));
    } else {
        methods.append(&download_row(
            utau_title,
            tr("Sings what you say, following the melody of your voice. UTAU or DiffSinger. Needs a download"),
            "audio-x-generic-symbolic",
            "win.download-models",
        ));
    }

    let heading = gtk::Label::builder()
        .label(tr("How Should It Sound?"))
        .css_classes(["title-2"])
        .build();
    let sub = gtk::Label::builder()
        .label(tr("Pick a starting point"))
        .css_classes(["dimmed"])
        .build();
    let method_content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    method_content.append(&heading);
    method_content.append(&sub);
    methods.set_margin_top(18);
    method_content.append(&methods);
    nav.add(&page(&tr("New Voice"), "method", &method_content, None));

    // ── Step 2a: from a recording ─────────────────────────────────────────
    {
        let sample_row = adw::ActionRow::builder()
            .title(tr("Voice Sample"))
            .subtitle(tr("No sample yet"))
            .build();
        let record = gtk::ToggleButton::builder()
            .icon_name("media-record-symbolic")
            .tooltip_text(tr("Record"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let open = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text(tr("Choose File…"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        sample_row.add_suffix(&record);
        sample_row.add_suffix(&open);

        let name = adw::EntryRow::builder().title(tr("Name")).build();
        let picture_row = picture_row(state, &draft);
        let consent = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        let consent_row = adw::ActionRow::builder()
            .title(tr("I have permission to use this person’s voice"))
            .activatable_widget(&consent)
            .build();
        consent_row.add_prefix(&consent);

        let warning = gtk::Label::builder()
            .css_classes(["caption", "warning"])
            .wrap(true)
            .xalign(0.0)
            .visible(false)
            .build();
        let preview = preview_button();
        let create = create_button();

        let update = Rc::new({
            let (draft, sample_row, warning) = (draft.clone(), sample_row.clone(), warning.clone());
            let (name, consent, preview, create) = (
                name.clone(),
                consent.clone(),
                preview.clone(),
                create.clone(),
            );
            move || {
                let sample = draft.sample.borrow();
                let recording = draft.recording_since.get().is_some();
                if !recording {
                    sample_row.set_subtitle(&match sample.as_ref() {
                        // Translators: {} is a length in seconds, like 8.2.
                        Some(audio) => {
                            tr("{} s of audio").replace("{}", &format!("{:.1}", audio.seconds()))
                        }
                        None => tr("No sample yet"),
                    });
                }
                let advice = sample.as_ref().and_then(sample_advice);
                warning.set_visible(advice.is_some());
                warning.set_label(&advice.unwrap_or_default());
                let usable =
                    sample.as_ref().is_some_and(|audio| audio.seconds() >= 1.0) && !recording;
                preview.set_sensitive(usable);
                create
                    .set_sensitive(usable && !name.text().trim().is_empty() && consent.is_active());
            }
        });
        update();
        name.connect_changed({
            let update = update.clone();
            move |_| update()
        });
        consent.connect_toggled({
            let update = update.clone();
            move |_| update()
        });

        record.connect_toggled({
            let (state, draft, update, sample_row) = (
                state.clone(),
                draft.clone(),
                update.clone(),
                sample_row.clone(),
            );
            move |button| {
                let engine = state.engine.borrow();
                let Some(engine) = engine.as_ref() else {
                    return;
                };
                if button.is_active() {
                    engine.start_recording();
                    draft.recording_since.set(Some(Instant::now()));
                    button.set_tooltip_text(Some(&tr("Stop")));
                    button.add_css_class("destructive-action");
                    // Show the elapsed time and stop when the recorder is full.
                    glib::timeout_add_local(Duration::from_millis(100), {
                        let (draft, sample_row, button) =
                            (draft.clone(), sample_row.clone(), button.downgrade());
                        move || {
                            let (Some(since), Some(button)) =
                                (draft.recording_since.get(), button.upgrade())
                            else {
                                return glib::ControlFlow::Break;
                            };
                            let elapsed = since.elapsed();
                            // Translators: {} is a length in seconds, like 8.2.
                            sample_row.set_subtitle(
                                &tr("Recording… {} s")
                                    .replace("{}", &format!("{:.1}", elapsed.as_secs_f32())),
                            );
                            if elapsed >= MAX_RECORDING {
                                button.set_active(false);
                                return glib::ControlFlow::Break;
                            }
                            glib::ControlFlow::Continue
                        }
                    });
                } else if draft.recording_since.take().is_some() {
                    let samples = engine.stop_recording();
                    draft.sample.replace(Some(wav::Audio {
                        samples,
                        sample_rate: SAMPLE_RATE,
                    }));
                    button.set_tooltip_text(Some(&tr("Record")));
                    button.remove_css_class("destructive-action");
                }
                update();
            }
        });

        open.connect_clicked({
            let (state, draft, update) = (state.clone(), draft.clone(), update.clone());
            move |_| {
                let filter = gtk::FileFilter::new();
                filter.set_name(Some(&tr("WAV audio")));
                filter.add_mime_type("audio/x-wav");
                filter.add_mime_type("audio/wav");
                filter.add_suffix("wav");
                let chooser = gtk::FileDialog::builder()
                    .title(tr("Choose a Voice Sample"))
                    .default_filter(&filter)
                    .build();
                chooser.open(Some(&state.widgets.window), gio::Cancellable::NONE, {
                    let (state, draft, update) = (state.clone(), draft.clone(), update.clone());
                    move |result| {
                        let Some(path) = result.ok().and_then(|file| file.path()) else {
                            return;
                        };
                        match wav::read(&path) {
                            Ok(audio) => {
                                draft.sample.replace(Some(audio));
                            }
                            Err(err) => {
                                log::warn!("could not read the sample: {err:#}");
                                state.toast(&tr("That file could not be read. Use a WAV file"));
                            }
                        }
                        update();
                    }
                });
            }
        });

        preview.connect_clicked({
            let (state, draft) = (state.clone(), draft.clone());
            move |_| {
                if let Some(selection) = cloned_selection(&draft) {
                    play_preview(&state, selection);
                }
            }
        });
        create.connect_clicked({
            let (state, draft, dialog, name) =
                (state.clone(), draft.clone(), dialog.clone(), name.clone());
            move |_| {
                let sample = draft.sample.borrow();
                let Some(audio) = sample.as_ref() else {
                    return;
                };
                save(
                    &state,
                    &dialog,
                    &draft,
                    &name.text(),
                    NewVoice::Sample(audio),
                );
            }
        });

        let sample_list = boxed_list(&[sample_row.upcast_ref()]);
        let details = boxed_list(&[
            name.upcast_ref(),
            picture_row.upcast_ref(),
            consent_row.upcast_ref(),
        ]);
        let column = column(&[
            sample_list.upcast_ref(),
            warning.upcast_ref(),
            details.upcast_ref(),
            preview.upcast_ref(),
        ]);
        nav.add(&page(
            &tr("From a Recording"),
            "recording",
            &column,
            Some(&create),
        ));

        // Leaving the dialog mid-recording stops the recorder.
        dialog.connect_closed({
            let (state, draft) = (state.clone(), draft.clone());
            move |_| {
                if draft.recording_since.take().is_some() {
                    if let Some(engine) = state.engine.borrow().as_ref() {
                        engine.stop_recording();
                    }
                }
            }
        });
    }

    // ── Step 2b: a built-in voice ─────────────────────────────────────────
    {
        let speaker = adw::SpinRow::with_range(1.0, f64::from(BUILTIN_SPEAKERS), 1.0);
        speaker.set_title(&tr("Voice"));
        let name = adw::EntryRow::builder().title(tr("Name")).build();
        let picture_row = picture_row(state, &draft);
        let preview = preview_button();
        let create = create_button();
        create.set_sensitive(false);
        name.connect_changed({
            let create = create.clone();
            move |name| create.set_sensitive(!name.text().trim().is_empty())
        });

        preview.connect_clicked({
            let (state, speaker) = (state.clone(), speaker.clone());
            move |_| play_preview(&state, builtin_selection(speaker.value() as i32 - 1))
        });
        create.connect_clicked({
            let (state, draft, dialog) = (state.clone(), draft.clone(), dialog.clone());
            let (name, speaker) = (name.clone(), speaker.clone());
            move |_| {
                let voice = NewVoice::Builtin {
                    speaker: speaker.value() as i32 - 1,
                };
                save(&state, &dialog, &draft, &name.text(), voice);
            }
        });

        let list = boxed_list(&[
            speaker.upcast_ref(),
            name.upcast_ref(),
            picture_row.upcast_ref(),
        ]);
        let column = column(&[list.upcast_ref(), preview.upcast_ref()]);
        nav.add(&page(
            &tr("Built-In Voice"),
            "builtin",
            &column,
            Some(&create),
        ));
    }

    // ── Step 2c: the user's own voice ─────────────────────────────────────
    {
        let name = adw::EntryRow::builder().title(tr("Name")).build();
        let (filters, filter_ids) = crate::filter_profiles_ui::chooser_row(state, None);
        let picture_row = picture_row(state, &draft);
        let create = create_button();
        create.set_sensitive(false);
        name.connect_changed({
            let create = create.clone();
            move |name| create.set_sensitive(!name.text().trim().is_empty())
        });
        create.connect_clicked({
            let (state, draft, dialog) = (state.clone(), draft.clone(), dialog.clone());
            let (name, filters) = (name.clone(), filters.clone());
            move |_| {
                let chosen = crate::filter_profiles_ui::chosen(&filters, &filter_ids);
                let picture = draft.picture.borrow().clone();
                let made = state
                    .store
                    .create(&name.text(), NewVoice::Microphone, 1.0, picture.as_deref())
                    .and_then(|mut preset| {
                        preset.filters = chosen;
                        state.store.save(&preset)?;
                        Ok(preset)
                    });
                match made {
                    Ok(preset) => use_new(&state, &dialog, &preset.id),
                    Err(err) => {
                        log::error!("could not create the voice: {err:#}");
                        state.toast(&tr("The voice could not be saved"));
                    }
                }
            }
        });
        let list = boxed_list(&[
            name.upcast_ref(),
            filters.upcast_ref(),
            picture_row.upcast_ref(),
        ]);
        let hint = gtk::Label::builder()
            .label(tr("New filter profiles are made on the Processing page"))
            .css_classes(["dimmed", "caption"])
            .wrap(true)
            .build();
        let column = column(&[list.upcast_ref(), hint.upcast_ref()]);
        nav.add(&page(&tr("Your Own Voice"), "own", &column, Some(&create)));
    }

    let rvc_page = rvc_page(state, &dialog, &draft);
    nav.add(&rvc_page);
    nav.add(&utau_page(state, &dialog, &draft));
    nav.add(&crate::online_voice::page(state, &dialog, &draft));
    nav.add(&classic_page(state, &dialog, &draft));

    dialog.present(Some(&state.widgets.window));
}

/// Step 2c: an RVC voice.
fn rvc_page(state: &Rc<State>, dialog: &adw::Dialog, draft: &Rc<Draft>) -> adw::NavigationPage {
    let model: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    let index: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    let name = adw::EntryRow::builder().title(tr("Name")).build();
    let (pitch, expression) = manner_rows(0.0, DEFAULT_EXPRESSION);
    let consent = gtk::CheckButton::builder()
        .valign(gtk::Align::Center)
        .build();
    let consent_row = adw::ActionRow::builder()
        .title(tr("I have permission to use this person’s voice"))
        .activatable_widget(&consent)
        .build();
    consent_row.add_prefix(&consent);
    let create = create_button();

    let update = Rc::new({
        let (model, name) = (model.clone(), name.clone());
        let (consent, create) = (consent.clone(), create.clone());
        move || {
            create.set_sensitive(
                model.borrow().is_some() && !name.text().trim().is_empty() && consent.is_active(),
            );
        }
    });
    update();
    name.connect_changed({
        let update = update.clone();
        move |_| update()
    });
    consent.connect_toggled({
        let update = update.clone();
        move |_| update()
    });

    let index_row = file_row(
        state,
        &tr("Index"),
        &tr("Optional .index file, which brings the voice closer to the original"),
        &tr("RVC indexes"),
        &["index"],
        {
            let index = index.clone();
            move |path| {
                index.replace(Some(path.to_path_buf()));
            }
        },
    );
    let model_row = file_row(
        state,
        &tr("Voice"),
        &tr("The .pth file, or the .zip it came in"),
        &tr("RVC voices"),
        &["pth", "zip"],
        {
            let (model, index) = (model.clone(), index.clone());
            let (index_row, name) = (index_row.clone(), name.clone());
            move |path| {
                if name.text().trim().is_empty() {
                    name.set_text(&path.file_stem().unwrap_or_default().to_string_lossy());
                }
                if index.borrow().is_none() {
                    if let Some(beside) = rvc::index_beside(path) {
                        show_file(&index_row, &beside);
                        index.replace(Some(beside));
                    }
                }
                model.replace(Some(path.to_path_buf()));
                update();
            }
        },
    );

    create.connect_clicked({
        let (state, dialog, draft) = (state.clone(), dialog.clone(), draft.clone());
        let name = name.clone();
        let (pitch, expression) = (pitch.clone(), expression.clone());
        move |button| {
            let Some(model) = model.borrow().clone() else {
                return;
            };
            button.set_sensitive(false);
            // Copying can take a moment.
            let work = {
                let (store, index) = (state.store.clone(), index.borrow().clone());
                let (name, picture) = (name.text().to_string(), draft.picture.borrow().clone());
                let (pitch, expression) = (pitch.value() as f32, expression.value() as f32);
                gio::spawn_blocking(move || {
                    let voice = NewVoice::Rvc {
                        model: &model,
                        index: index.as_deref(),
                        pitch,
                        expression,
                    };
                    store.create(&name, voice, 1.0, picture.as_deref())
                })
            };
            let (state, dialog, button) = (state.clone(), dialog.clone(), button.clone());
            glib::spawn_future_local(async move {
                match work.await {
                    Ok(Ok(preset)) => use_new(&state, &dialog, &preset.id),
                    Ok(Err(err)) => {
                        log::error!("could not add the RVC voice: {err:#}");
                        state.toast(&tr("That file is not an RVC voice that can be used"));
                        button.set_sensitive(true);
                    }
                    Err(_) => button.set_sensitive(true),
                }
            });
        }
    });

    let files = boxed_list(&[model_row.upcast_ref(), index_row.upcast_ref()]);
    let sound = boxed_list(&[pitch.upcast_ref(), expression.upcast_ref()]);
    let details = boxed_list(&[
        name.upcast_ref(),
        picture_row(state, draft).upcast_ref(),
        consent_row.upcast_ref(),
    ]);
    let column = column(&[files.upcast_ref(), sound.upcast_ref(), details.upcast_ref()]);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&column)
        .build();
    page(&tr("RVC Voice"), "rvc", &scroll, Some(&create))
}

/// Step 2e: a classic formant voice.
fn classic_page(state: &Rc<State>, dialog: &adw::Dialog, draft: &Rc<Draft>) -> adw::NavigationPage {
    let engines: Vec<String> = Engine::ALL
        .iter()
        .map(|engine| match engine {
            // Translators: {} is a name, SharpVox.
            Engine::SharpVox => tr("{} (like DECtalk)").replace("{}", engine.name()),
            // Translators: {} is a name, Whackintalk.
            Engine::Whackintalk => tr("{} (like MacinTalk)").replace("{}", engine.name()),
            // Translators: {} is a name, TI LPC.
            Engine::Lpc => tr("{} (like Speak & Spell)").replace("{}", engine.name()),
        })
        .collect();
    let engine_names: Vec<&str> = engines.iter().map(String::as_str).collect();
    let engine_row = adw::ComboRow::builder()
        .title(tr("Engine"))
        .model(&gtk::StringList::new(&engine_names))
        .build();
    let voice_row = adw::ComboRow::builder().title(tr("Voice")).build();
    let limit = f64::from(transmogrify_core::presets::MAX_PITCH);
    let pitch = adw::SpinRow::with_range(-limit, limit, 1.0);
    pitch.set_title(&tr("Pitch"));
    pitch.set_subtitle(&tr("Semitones above the voice’s own"));
    pitch.set_value(0.0);
    let live = adw::SwitchRow::builder()
        .title(tr("Change My Voice Live"))
        .subtitle(tr("The chip says what you say, as you say it"))
        .build();
    live.connect_active_notify({
        let pitch = pitch.clone();
        move |live| {
            pitch.set_subtitle(&if live.is_active() {
                tr("Semitones above yours")
            } else {
                tr("Semitones above the voice’s own")
            });
        }
    });
    let name = adw::EntryRow::builder().title(tr("Name")).build();
    let given_name: Rc<RefCell<String>> = Rc::default();
    let picture = picture_row(state, draft);
    let preview = preview_button();
    let create = create_button();

    let engine = {
        let engine_row = engine_row.clone();
        move || Engine::ALL[engine_row.selected() as usize % Engine::ALL.len()]
    };
    let chosen = Rc::new({
        let (engine, voice_row, pitch) = (engine.clone(), voice_row.clone(), pitch.clone());
        let live = live.clone();
        move || {
            let engine = engine();
            let voices = engine.voices();
            let (id, _) = voices.get(voice_row.selected() as usize)?;
            Some(ClassicVoice {
                engine,
                voice: id.to_string(),
                pitch: pitch.value() as f32,
                live: engine == Engine::Lpc && live.is_active(),
            })
        }
    });
    // Fills in the name of the voice unless the user typed one.
    let name_voice = Rc::new({
        let (engine, voice_row, name, given_name) = (
            engine.clone(),
            voice_row.clone(),
            name.clone(),
            given_name.clone(),
        );
        move || {
            let voices = engine().voices();
            if let Some((_, voice_name)) = voices.get(voice_row.selected() as usize) {
                let current = name.text().trim().to_string();
                if current.is_empty() || current == *given_name.borrow() {
                    name.set_text(voice_name);
                    given_name.replace(voice_name.to_string());
                }
            }
        }
    });
    let show_voices = {
        let (engine, voice_row, name_voice) =
            (engine.clone(), voice_row.clone(), name_voice.clone());
        let live = live.clone();
        move || {
            live.set_visible(engine() == Engine::Lpc);
            let voices = engine().voices();
            let names: Vec<&str> = voices.iter().map(|(_, name)| *name).collect();
            voice_row.set_model(Some(&gtk::StringList::new(&names)));
            voice_row.set_selected(0);
            name_voice();
        }
    };
    show_voices();
    engine_row.connect_selected_notify(move |_| show_voices());
    voice_row.connect_selected_notify(move |_| name_voice());
    name.connect_changed({
        let create = create.clone();
        move |name| create.set_sensitive(!name.text().trim().is_empty())
    });

    preview.connect_clicked({
        let (state, chosen) = (state.clone(), chosen.clone());
        move |_| {
            if let Some(mut voice) = chosen() {
                // Live, it would follow the speaker; the preview says a line.
                voice.live = false;
                play_preview(
                    &state,
                    VoiceSelection {
                        model: VoiceModel::Classic,
                        params: VoiceParams {
                            classic: Some(Arc::new(voice)),
                            ..VoiceParams::default()
                        },
                    },
                );
            }
        }
    });
    create.connect_clicked({
        let (state, dialog, draft) = (state.clone(), dialog.clone(), draft.clone());
        let (name, chosen) = (name.clone(), chosen.clone());
        move |_| {
            if let Some(voice) = chosen() {
                save(
                    &state,
                    &dialog,
                    &draft,
                    &name.text(),
                    NewVoice::Classic(voice),
                );
            }
        }
    });

    let hint = gtk::Label::builder()
        .label(tr("In typed text, commands change the voice as it speaks: [:rate 250] or [:voice betty] for SharpVox and TI LPC, [[rate 250]] or [[pbas 150]] for Whackintalk"))
        .css_classes(["caption", "dimmed"])
        .wrap(true)
        .xalign(0.0)
        .build();
    let sound = boxed_list(&[
        engine_row.upcast_ref(),
        voice_row.upcast_ref(),
        live.upcast_ref(),
        pitch.upcast_ref(),
    ]);
    let details = boxed_list(&[name.upcast_ref(), picture.upcast_ref()]);
    let column = column(&[
        sound.upcast_ref(),
        hint.upcast_ref(),
        details.upcast_ref(),
        preview.upcast_ref(),
    ]);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&column)
        .build();
    page(&tr("Classic Voice"), "classic", &scroll, Some(&create))
}

/// Step 2d: a UTAU voicebank.
fn utau_page(state: &Rc<State>, dialog: &adw::Dialog, draft: &Rc<Draft>) -> adw::NavigationPage {
    let bank: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    let name = adw::EntryRow::builder().title(tr("Name")).build();
    let picture = picture_row(state, draft);
    let (pitch, expression) = manner_rows(0.0, DEFAULT_UTAU_EXPRESSION);
    pitch.set_subtitle(&utau_pitch_hint());
    let terms = gtk::CheckButton::builder()
        .valign(gtk::Align::Center)
        .build();
    let terms_row = adw::ActionRow::builder()
        .title(tr("The voicebank’s terms allow how I will use it"))
        .activatable_widget(&terms)
        .build();
    terms_row.add_prefix(&terms);
    let create = create_button();

    let update = Rc::new({
        let (bank, name) = (bank.clone(), name.clone());
        let (terms, create) = (terms.clone(), create.clone());
        move || {
            create.set_sensitive(
                bank.borrow().is_some() && !name.text().trim().is_empty() && terms.is_active(),
            );
        }
    });
    update();
    name.connect_changed({
        let update = update.clone();
        move |_| update()
    });
    terms.connect_toggled({
        let update = update.clone();
        move |_| update()
    });

    let bank_row = adw::ActionRow::builder()
        .title(tr("Voicebank"))
        .subtitle(tr("A voicebank folder, or the .zip it came in"))
        .build();
    let choose_folder = gtk::Button::builder()
        .label(tr("Folder…"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let choose_file = gtk::Button::builder()
        // Translators: a button that opens a .zip file.
        .label(tr("Zip…"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    bank_row.add_suffix(&choose_folder);
    bank_row.add_suffix(&choose_file);

    // Reads what the voicebank says about itself, to fill in the rest.
    let chosen = Rc::new({
        let (state, draft, bank, update) =
            (state.clone(), draft.clone(), bank.clone(), update.clone());
        let (bank_row, name, picture) =
            (bank_row.downgrade(), name.downgrade(), picture.downgrade());
        move |path: PathBuf| {
            let (state, draft, bank, update) =
                (state.clone(), draft.clone(), bank.clone(), update.clone());
            let (bank_row, name, picture) = (bank_row.clone(), name.clone(), picture.clone());
            glib::spawn_future_local(async move {
                let source = path.clone();
                let about = gio::spawn_blocking(move || utau::about(&source)).await;
                let (Some(bank_row), Some(name), Some(picture)) =
                    (bank_row.upgrade(), name.upgrade(), picture.upgrade())
                else {
                    return;
                };
                let about = match about {
                    Ok(Ok(about)) => about,
                    Ok(Err(err)) => {
                        log::warn!("not a voicebank: {}: {err:#}", path.display());
                        state.toast(&tr("That is not a UTAU or DiffSinger voicebank"));
                        return;
                    }
                    Err(_) => return,
                };
                if about.diffsinger && !rvc::library(&models_dir()).is_file() {
                    // It runs on what RVC voices download.
                    let toast = adw::Toast::builder()
                        .title(tr("DiffSinger voicebanks need the download for RVC voices"))
                        .button_label(tr("Download…"))
                        .action_name("win.download-rvc")
                        .timeout(0)
                        .build();
                    state.widgets.toasts.add_toast(toast);
                }
                show_file(&bank_row, &path);
                if name.text().trim().is_empty() {
                    let fallback = path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    name.set_text(about.name.as_deref().unwrap_or(&fallback));
                }
                if draft.picture.borrow().is_none() {
                    if let Some(saved) = about.image.and_then(|(_, bytes)| save_picture(&bytes)) {
                        picture.set_subtitle(&tr("From the voicebank"));
                        draft.picture.replace(Some(saved));
                    }
                }
                bank.replace(Some(path));
                update();
            });
        }
    });
    choose_folder.connect_clicked({
        let (state, chosen) = (state.clone(), chosen.clone());
        move |_| {
            let chooser = gtk::FileDialog::builder().title(tr("Voicebank")).build();
            let chosen = chosen.clone();
            chooser.select_folder(
                Some(&state.widgets.window),
                gio::Cancellable::NONE,
                move |result| {
                    if let Some(path) = result.ok().and_then(|file| file.path()) {
                        chosen(path);
                    }
                },
            );
        }
    });
    choose_file.connect_clicked({
        let (state, chosen) = (state.clone(), chosen.clone());
        move |_| {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(&tr("Voicebank archives")));
            filter.add_suffix("zip");
            filter.add_suffix("uar");
            let chooser = gtk::FileDialog::builder()
                .title(tr("Voicebank"))
                .default_filter(&filter)
                .build();
            let chosen = chosen.clone();
            chooser.open(
                Some(&state.widgets.window),
                gio::Cancellable::NONE,
                move |result| {
                    if let Some(path) = result.ok().and_then(|file| file.path()) {
                        chosen(path);
                    }
                },
            );
        }
    });

    create.connect_clicked({
        let (state, dialog, draft) = (state.clone(), dialog.clone(), draft.clone());
        let name = name.clone();
        let (pitch, expression) = (pitch.clone(), expression.clone());
        move |button| {
            let Some(bank) = bank.borrow().clone() else {
                return;
            };
            button.set_sensitive(false);
            // Voicebanks are hundreds of megabytes.
            let work = {
                let store = state.store.clone();
                let (name, picture) = (name.text().to_string(), draft.picture.borrow().clone());
                let (pitch, expression) = (pitch.value() as f32, expression.value() as f32);
                gio::spawn_blocking(move || {
                    let voice = NewVoice::Utau {
                        bank: &bank,
                        pitch,
                        expression,
                    };
                    store.create(&name, voice, 1.0, picture.as_deref())
                })
            };
            let (state, dialog, button) = (state.clone(), dialog.clone(), button.clone());
            glib::spawn_future_local(async move {
                match work.await {
                    Ok(Ok(preset)) => use_new(&state, &dialog, &preset.id),
                    Ok(Err(err)) => {
                        button.set_sensitive(true);
                        if let Some(missing) = err.downcast_ref::<MissingVocoder>() {
                            ask_for_vocoder(&state, &missing.name, &button);
                        } else {
                            log::error!("could not add the voicebank: {err:#}");
                            state.toast(&tr("That voicebank cannot be used"));
                        }
                    }
                    Err(_) => button.set_sensitive(true),
                }
            });
        }
    });

    let hint = gtk::Label::builder()
        .label(tr("Japanese and English UTAU voicebanks (ARPAsing) work, and DiffSinger voicebanks. Speak English: Japanese voicebanks sing it as Japanese would"))
        .css_classes(["caption", "dimmed"])
        .wrap(true)
        .xalign(0.0)
        .build();
    let files = boxed_list(&[bank_row.upcast_ref()]);
    let sound = boxed_list(&[pitch.upcast_ref(), expression.upcast_ref()]);
    let details = boxed_list(&[
        name.upcast_ref(),
        picture.upcast_ref(),
        terms_row.upcast_ref(),
    ]);
    let column = column(&[
        files.upcast_ref(),
        hint.upcast_ref(),
        sound.upcast_ref(),
        details.upcast_ref(),
    ]);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&column)
        .build();
    page(&tr("UTAU Voicebank"), "utau", &scroll, Some(&create))
}

/// Keeps a voicebank's picture (often a BMP) as a PNG to use for the voice.
fn save_picture(bytes: &[u8]) -> Option<PathBuf> {
    let texture = gtk::gdk::Texture::from_bytes(&glib::Bytes::from(bytes)).ok()?;
    let folder = glib::user_cache_dir().join("transmogrify");
    std::fs::create_dir_all(&folder).ok()?;
    let path = folder.join("voicebank-picture.png");
    texture.save_to_png(&path).ok()?;
    Some(path)
}

/// Shows which file was chosen.
fn show_file(row: &adw::ActionRow, path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    row.set_subtitle(&glib::markup_escape_text(&name));
}

/// A row for choosing a file.
fn file_row(
    state: &Rc<State>,
    title: &str,
    subtitle: &str,
    kind: &str,
    suffixes: &[&str],
    chosen: impl Fn(&Path) + 'static,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    let choose = gtk::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text(tr("Choose File…"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    row.add_suffix(&choose);
    row.set_activatable_widget(Some(&choose));
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(kind));
    for suffix in suffixes {
        filter.add_suffix(suffix);
    }
    let chooser = gtk::FileDialog::builder()
        .title(title)
        .default_filter(&filter)
        .build();
    let chosen = Rc::new(chosen);
    choose.connect_clicked({
        let (state, row) = (state.clone(), row.downgrade());
        move |_| {
            let (row, chosen) = (row.clone(), chosen.clone());
            chooser.open(
                Some(&state.widgets.window),
                gio::Cancellable::NONE,
                move |result| {
                    let path = result.ok().and_then(|file| file.path());
                    if let (Some(path), Some(row)) = (path, row.upgrade()) {
                        show_file(&row, &path);
                        chosen(&path);
                    }
                },
            );
        }
    });
    row
}

/// A navigation page with a header bar; `action` goes at the end of it.
pub(crate) fn page(
    title: &str,
    tag: &str,
    content: &impl IsA<gtk::Widget>,
    action: Option<&gtk::Button>,
) -> adw::NavigationPage {
    let header = adw::HeaderBar::new();
    if let Some(action) = action {
        header.pack_end(action);
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(content));
    adw::NavigationPage::builder()
        .title(title)
        .tag(tag)
        .child(&toolbar)
        .build()
}

pub(crate) fn column(children: &[&gtk::Widget]) -> gtk::Box {
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    for child in children {
        column.append(*child);
    }
    column
}

pub(crate) fn boxed_list(rows: &[&gtk::Widget]) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for row in rows {
        list.append(*row);
    }
    list
}

pub(crate) fn preview_button() -> gtk::Button {
    gtk::Button::builder()
        .label(tr("Preview"))
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .build()
}

pub(crate) fn create_button() -> gtk::Button {
    gtk::Button::builder()
        .label(tr("Create"))
        .css_classes(["suggested-action"])
        .build()
}

/// A row for choosing the preset's picture.
pub(crate) fn picture_row(state: &Rc<State>, draft: &Rc<Draft>) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr("Picture"))
        .subtitle(tr("Optional"))
        .build();
    let choose = gtk::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text(tr("Choose a Picture"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    row.add_suffix(&choose);
    choose.connect_clicked({
        let (state, draft, row) = (state.clone(), draft.clone(), row.clone());
        move |_| {
            let chooser = gtk::FileDialog::builder()
                .title(tr("Choose a Picture"))
                .default_filter(&image_filter())
                .build();
            chooser.open(Some(&state.widgets.window), gio::Cancellable::NONE, {
                let (draft, row) = (draft.clone(), row.clone());
                move |result| {
                    if let Some(path) = result.ok().and_then(|file| file.path()) {
                        let file_name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        row.set_subtitle(&glib::markup_escape_text(&file_name));
                        draft.picture.replace(Some(path));
                    }
                }
            });
        }
    });
    row
}

/// Plain advice about a sample that will clone poorly, if any.
fn sample_advice(audio: &wav::Audio) -> Option<String> {
    let peak = audio.samples.iter().fold(0f32, |peak, s| peak.max(s.abs()));
    if audio.seconds() < 3.0 {
        Some(tr("The sample is short. About ten seconds works best"))
    } else if peak >= 0.99 {
        Some(tr("The sample is distorted. Record a little quieter"))
    } else if peak < 0.05 {
        Some(tr(
            "The sample is very quiet. Move closer to the microphone",
        ))
    } else {
        None
    }
}

fn cloned_selection(draft: &Draft) -> Option<VoiceSelection> {
    let sample = draft.sample.borrow();
    let audio = sample.as_ref()?;
    Some(VoiceSelection {
        model: CloneEngine::default().model(&models_dir()),
        params: VoiceParams {
            reference: Some(Arc::new(ReferenceClip {
                samples: audio.samples.clone(),
                sample_rate: audio.sample_rate,
                text: None,
            })),
            ..VoiceParams::default()
        },
    })
}

fn builtin_selection(speaker: i32) -> VoiceSelection {
    VoiceSelection {
        model: VoiceModel::Supertonic,
        params: VoiceParams {
            speaker,
            ..VoiceParams::default()
        },
    }
}

/// Speaks a test line on the user's speakers only.
pub(crate) fn play_preview(state: &State, selection: VoiceSelection) {
    let text = tr("This is how your new voice sounds.");
    state.toast(&if preview(state, &text, selection) {
        tr("Preparing the preview…")
    } else {
        tr("The voice is not available")
    });
}

pub(crate) fn save(
    state: &Rc<State>,
    dialog: &adw::Dialog,
    draft: &Draft,
    name: &str,
    voice: NewVoice,
) {
    let picture = draft.picture.borrow();
    match state.store.create(name, voice, 1.0, picture.as_deref()) {
        Ok(preset) => {
            use_new(state, dialog, &preset.id);
        }
        Err(err) => {
            log::error!("could not create the voice: {err:#}");
            state.toast(&tr("The voice could not be saved"));
        }
    }
}

/// Switches to a voice that was just made.
fn use_new(state: &Rc<State>, dialog: &adw::Dialog, id: &str) {
    state.presets.replace(state.store.list());
    activate_voice(state, ActiveVoice::Preset(id.to_string()));
    presets_view::rebuild(state);
    state.widgets.stack.set_visible_child_name("voice");
    dialog.close();
}

/// A DiffSinger voicebank names a vocoder that comes apart from it: asks
/// for its package, then tries `create` again.
fn ask_for_vocoder(state: &Rc<State>, name: &str, create: &gtk::Button) {
    let alert = adw::AlertDialog::builder()
        .heading(tr("This Voicebank Needs a Vocoder"))
        .body(
            // Translators: {} is the vocoder's name, like pc_nsf_hifigan.
            tr(
                "It sings through the vocoder “{}”, which comes apart from it as a .oudep file. \
                Download that, then add it here. Vocoders installed for OpenUtau are found \
                without this.",
            )
            .replace("{}", name),
        )
        .close_response("cancel")
        .default_response("add")
        .build();
    alert.add_responses(&[
        ("cancel", &tr("Cancel")),
        ("list", &tr("List of Vocoders")),
        ("add", &tr("Add Vocoder…")),
    ]);
    alert.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    alert.connect_response(None, {
        let (state, create) = (state.clone(), create.clone());
        move |_, response| match response {
            "list" => {
                gtk::UriLauncher::new(VOCODERS_PAGE).launch(
                    Some(&state.widgets.window),
                    gio::Cancellable::NONE,
                    |_| {},
                );
            }
            "add" => choose_vocoder(&state, &create),
            _ => {}
        }
    });
    alert.present(Some(&state.widgets.window));
}

fn choose_vocoder(state: &Rc<State>, create: &gtk::Button) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("Vocoder packages")));
    filter.add_suffix("oudep");
    filter.add_suffix("zip");
    let chooser = gtk::FileDialog::builder()
        .title(tr("Vocoder"))
        .default_filter(&filter)
        .build();
    let (state, create) = (state.clone(), create.clone());
    chooser.open(
        Some(&state.widgets.window.clone()),
        gio::Cancellable::NONE,
        move |result| {
            let Some(path) = result.ok().and_then(|file| file.path()) else {
                return;
            };
            let work = gio::spawn_blocking(move || vocoders::add(&path));
            glib::spawn_future_local(async move {
                match work.await {
                    Ok(Ok(name)) => {
                        log::info!("added the DiffSinger vocoder {name}");
                        // Now the voicebank can have it.
                        create.emit_clicked();
                    }
                    Ok(Err(err)) => {
                        log::error!("could not add the vocoder: {err:#}");
                        state.toast(&tr("That is not a vocoder"));
                    }
                    Err(_) => {}
                }
            });
        },
    );
}
