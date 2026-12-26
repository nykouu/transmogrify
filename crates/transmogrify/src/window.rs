//! The main window: a Voice view with the live indicator, transcript,
//! levels and typed speech, and a Presets view with the saved voices.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use transmogrify_core::audio::{AudioConfig, AudioEngine, LinkState, OutputSource};
use transmogrify_core::chain::ChainConfig;
use transmogrify_core::filter_profiles::{Profiles, STANDARD};
use transmogrify_core::live::LiveVoice;
use transmogrify_core::microphone;
use transmogrify_core::models::{
    missing_filter_packages, missing_packages, models_dir, stt_installed,
};
use transmogrify_core::osc::{OscCommand, OscServer, OscStatus};
use transmogrify_core::pipeline::{Pipeline, PipelineEvent, VoiceSelection};
use transmogrify_core::presets::{ActiveVoice, CloneEngine, Preset, PresetStore, PresetVoice};
use transmogrify_core::rvc;
use transmogrify_core::settings::Settings;
use transmogrify_core::sounds::Soundboard;
use transmogrify_core::tts::{ReferenceClip, VoiceModel, VoiceParams};

use crate::downloads::Wanted;
use crate::i18n::tr;
use crate::processing_view::ProcessingView;
use crate::shortcuts::Shortcuts;
use crate::shortcuts::TALK;
use crate::sounds_view::SoundsView;
use crate::tray::{Tray, TrayCommand, TrayState, RECENT};
use crate::{
    downloads, new_voice, phrases, pictures, preferences, presets_view, processing_view, shortcuts,
    sounds_view, tour,
};

const RING_SIZE: i32 = 208;
const AVATAR_SIZE: i32 = 144;
/// Adwaita's yellow: the passthrough (real voice) colour.
const PASSTHROUGH_RGB: (f64, f64, f64) = (0.898, 0.647, 0.039);
/// Adwaita's blue: a transformed voice is live.
const VOICE_RGB: (f64, f64, f64) = (0.208, 0.518, 0.894);

const CSS: &str = "
.preset-card { padding: 18px 6px 12px; }
.preset-card.active, .sound-pad.active { box-shadow: inset 0 0 0 2px @accent_bg_color; }
.sound-pad { padding: 18px 12px; }
";

/// Whether the transformed voice can be used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VoiceStatus {
    /// No voice is wanted; nothing is loaded.
    Off,
    /// Models are missing or the voice failed.
    Unavailable,
    /// Models are loading.
    Loading,
    Ready,
}

/// Everything the views share.
pub struct State {
    pub engine: RefCell<Option<AudioEngine>>,
    pub pipeline: RefCell<Option<Pipeline>>,
    pub store: PresetStore,
    pub settings: RefCell<Settings>,
    pub osc: RefCell<Option<OscServer>>,
    pub shortcuts: Shortcuts,
    /// The microphone's filters and plugins.
    pub processing: RefCell<ChainConfig>,
    /// The profile [`State::processing`] belongs to, and where it is saved.
    pub filter_profile: RefCell<String>,
    pub filter_profiles: Profiles,
    pub processing_view: ProcessingView,
    pub sounds: RefCell<Soundboard>,
    /// Sounds that are playing now.
    pub playing_sounds: RefCell<HashSet<u32>>,
    pub sounds_view: SoundsView,
    /// While the noise gate is being set automatically: the stage, and the
    /// loudest sound so far.
    pub gate_probe: RefCell<Option<(u32, Rc<Cell<f32>>)>>,
    tray: RefCell<Option<Tray>>,
    /// What notifications last told about, see [`announce`].
    announced: RefCell<Option<TrayState>>,
    /// VRChat reports the user muted in game.
    game_muted: Cell<bool>,
    /// The push-to-talk key is held.
    talking: Cell<bool>,
    /// The virtual microphone carried sound at the last check.
    speaking: Cell<bool>,
    quiet_ticks: Cell<u32>,
    pub presets: RefCell<Vec<Preset>>,
    pub active: RefCell<ActiveVoice>,
    /// A voice is previewed although none is active.
    previewing: Cell<bool>,
    /// The voice starts as soon as the last one has stopped.
    start_pending: Cell<bool>,
    pub voice_status: Cell<VoiceStatus>,
    pub source: Cell<OutputSource>,
    /// Smoothed output level driving the ring (0.0 to 1.0).
    ring_level: Cell<f64>,
    /// Smoothed microphone level (0.0 to 1.0), for other views to show.
    pub input_level: Cell<f64>,
    /// The same after processing, which the Voice screen shows: what the
    /// voice hears, with noise taken out and nothing while muted.
    pub processed_level: Cell<f64>,
    muted: Cell<bool>,
    /// The two most recent phrases and the words still being recognized.
    previous_line: RefCell<String>,
    current_line: RefCell<String>,
    partial: RefCell<String>,
    /// The user is in the middle of a phrase.
    hearing: Cell<bool>,
    latency: Cell<Option<Duration>>,
    /// When a failed translation was last shown.
    translate_warned: Cell<Option<Instant>>,
    pub widgets: Widgets,
    /// The state itself, for code that only has a reference to it.
    this: std::cell::OnceCell<std::rc::Weak<State>>,
}

/// The widgets that change with the state.
pub struct Widgets {
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    pub stack: adw::ViewStack,
    pub grid: gtk::FlowBox,
    ring: gtk::DrawingArea,
    avatar: adw::Avatar,
    toggle: gtk::Button,
    mute: gtk::ToggleButton,
    monitor: gtk::ToggleButton,
    name: gtk::Label,
    hint: gtk::Label,
    previous: gtk::Label,
    current: gtk::Label,
    footer: gtk::Label,
    banner: adw::Banner,
    say_box: gtk::Box,
    /// Shows which microphone is in use.
    input_row: adw::ActionRow,
}

impl State {
    pub fn toast(&self, message: &str) {
        self.widgets.toasts.add_toast(adw::Toast::new(message));
    }

    /// Whether the microphone is on: always, unless push-to-talk is on and
    /// its key is not held.
    pub fn mic_open(&self) -> bool {
        !self.settings.borrow().push_to_talk || self.talking.get()
    }

    /// Whether the user's own voice goes out: no voice is active, or a
    /// preset of the user's own voice.
    pub fn rc(&self) -> Option<Rc<State>> {
        self.this.get().and_then(std::rc::Weak::upgrade)
    }

    pub fn own_voice(&self) -> bool {
        match &*self.active.borrow() {
            ActiveVoice::None => true,
            ActiveVoice::Default => false,
            ActiveVoice::Preset(id) => self
                .presets
                .borrow()
                .iter()
                .any(|p| &p.id == id && p.voice == PresetVoice::Microphone),
        }
    }

    /// The filter profile a voice uses: its own if it is still there.
    pub fn profile_of(&self, voice: &ActiveVoice) -> String {
        let id = match voice {
            ActiveVoice::Preset(id) => self
                .presets
                .borrow()
                .iter()
                .find(|p| &p.id == id)
                .and_then(|p| p.filters.clone()),
            other => self
                .settings
                .borrow()
                .voice_filters
                .get(other.key())
                .cloned(),
        };
        id.filter(|id| self.filter_profiles.exists(id))
            .unwrap_or_else(|| STANDARD.to_string())
    }

    /// Saves the filters, to the profile they belong to.
    pub fn save_filters(&self) {
        self.filter_profiles
            .save(&self.filter_profile.borrow(), &self.processing.borrow());
    }

    pub fn active_preset(&self) -> Option<Preset> {
        let active = self.active.borrow();
        let presets = self.presets.borrow();
        presets.iter().find(|p| active.is_preset(&p.id)).cloned()
    }

    /// What the active voice is called.
    pub fn voice_name(&self) -> String {
        self.name_of(&self.active.borrow())
    }

    /// What a voice is called; empty for a preset that is gone.
    fn name_of(&self, voice: &ActiveVoice) -> String {
        match voice {
            ActiveVoice::None => tr("None"),
            ActiveVoice::Default => tr("Default Voice"),
            ActiveVoice::Preset(id) => self
                .presets
                .borrow()
                .iter()
                .find(|p| &p.id == id)
                .map_or_else(String::new, |p| p.name.clone()),
        }
    }

    /// The voice settings for the active preset (or the default voice).
    pub fn selection(&self) -> VoiceSelection {
        let mut selection = match self.active_preset() {
            Some(preset) => match self.store.selection(&preset) {
                Ok(selection) => selection,
                Err(err) => {
                    log::warn!("preset {} is unusable: {err:#}", preset.id);
                    default_selection()
                }
            },
            None => default_selection(),
        };
        // Light mode: half the refinement steps for the built-in voices,
        // compressed weights for cloned ones.
        if self.settings.borrow().light_mode {
            match selection.model {
                VoiceModel::Supertonic => selection.params.steps = Some(4),
                VoiceModel::Zip => selection.params.light = true,
                VoiceModel::Pocket
                | VoiceModel::Qwen
                | VoiceModel::Utau
                | VoiceModel::Cloud
                | VoiceModel::Classic => {}
            }
        }
        selection
    }

    /// The active voice, if it changes speech while it is spoken.
    pub fn live_voice(&self) -> Option<LiveVoice> {
        self.store.live_voice(&self.active_preset()?)
    }
}

/// Re-applies the active voice after a setting that affects it changed.
pub fn reapply_voice(state: &State) {
    if let Some(pipeline) = state.pipeline.borrow().as_ref() {
        set_voice(state, pipeline);
    }
}

/// Switches a running pipeline to the active voice. Returns false if what
/// that voice needs is not installed, so the pipeline should start again to
/// say what is missing.
fn set_voice(state: &State, pipeline: &Pipeline) -> bool {
    let voice = state.live_voice();
    if voice.is_some() != pipeline.is_live() {
        let root = models_dir();
        let ready = match &voice {
            Some(LiveVoice::Rvc { .. }) => rvc::installed(&root),
            Some(LiveVoice::Chip { .. }) => true,
            None => stt_installed(&root),
        };
        if !ready {
            return false;
        }
        if let Some(engine) = state.engine.borrow().as_ref() {
            engine.set_live(voice.is_some());
        }
    }
    match voice {
        Some(voice) => pipeline.set_live_voice(voice),
        None => pipeline.set_voice(state.selection()),
    }
    true
}

/// Builds the window without showing it. Also tells whether the user wants it
/// hidden when the app starts at login.
pub fn build(app: &adw::Application) -> (adw::ApplicationWindow, bool) {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    // ── Voice view ────────────────────────────────────────────────────────
    let ring = gtk::DrawingArea::builder()
        .content_width(RING_SIZE)
        .content_height(RING_SIZE)
        .build();
    let avatar = adw::Avatar::builder()
        .size(AVATAR_SIZE)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    let indicator = gtk::Overlay::builder().child(&ring).build();
    indicator.add_overlay(&avatar);

    // The whole indicator is one button: it switches between the real
    // voice and the transformed voice.
    let toggle = gtk::Button::builder()
        .child(&indicator)
        .halign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .action_name("win.toggle-voice")
        .build();

    let name = gtk::Label::builder().css_classes(["title-2"]).build();
    let hint = gtk::Label::builder()
        .css_classes(["caption", "dimmed"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();

    // Transcript, like a lyrics view: the previous phrase faded, the
    // current one bright, words still being recognized dimmed.
    let previous = gtk::Label::builder()
        .css_classes(["dimmed"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .margin_top(18)
        .build();
    let current = gtk::Label::builder()
        .css_classes(["title-4"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .use_markup(true)
        .build();

    let input_level = level_bar();
    let output_level = level_bar();
    let input_row = adw::ActionRow::builder()
        .title(tr("Microphone"))
        .use_markup(false)
        .subtitle_lines(1)
        .build();
    input_row.add_suffix(&input_level);
    let output_row = adw::ActionRow::builder()
        .title(tr("Transmogrify Mic"))
        .build();
    output_row.add_suffix(&output_level);

    let levels = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    levels.append(&input_row);
    levels.append(&output_row);

    let footer = gtk::Label::builder()
        .css_classes(["caption", "dimmed", "numeric"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();

    // Typed speech: Enter speaks the text with the active voice.
    let say_entry = gtk::Entry::builder()
        .placeholder_text(tr("Type to speak"))
        .hexpand(true)
        .build();
    let say_button = gtk::Button::builder()
        .icon_name("mail-send-symbolic")
        .tooltip_text(tr("Speak"))
        .css_classes(["suggested-action"])
        .build();
    let say_box = gtk::Box::builder().spacing(6).margin_top(6).build();
    let phrases = gtk::MenuButton::builder()
        .icon_name("user-bookmarks-symbolic")
        .tooltip_text(tr("Quick Phrases"))
        .direction(gtk::ArrowType::Up)
        .build();
    say_box.append(&phrases);
    say_box.append(&say_entry);
    say_box.append(&say_button);

    let voice_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(24)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    voice_box.append(&toggle);
    voice_box.append(&name);
    voice_box.append(&hint);
    voice_box.append(&previous);
    voice_box.append(&current);
    let spacer = gtk::Box::builder().vexpand(true).height_request(18).build();
    voice_box.append(&spacer);
    voice_box.append(&levels);
    voice_box.append(&footer);
    voice_box.append(&say_box);

    let voice_clamp = adw::Clamp::builder()
        .maximum_size(420)
        .child(&voice_box)
        .build();

    // Explains why the transformed voice is not available.
    let banner = adw::Banner::builder().build();
    let voice_page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    voice_page.append(&banner);
    voice_page.append(&voice_clamp);

    // Shown instead of the Voice view when PipeWire cannot be reached.
    let retry = gtk::Button::builder()
        .label(tr("Try Again"))
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    let error_page = adw::StatusPage::builder()
        .icon_name("dialog-warning-symbolic")
        .title(tr("Audio Not Available"))
        .child(&retry)
        .build();

    let voice_stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .build();
    voice_stack.add_named(&voice_page, Some("live"));
    voice_stack.add_named(&error_page, Some("error"));

    // ── Presets view ──────────────────────────────────────────────────────
    let grid = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(true)
        .min_children_per_line(2)
        .max_children_per_line(4)
        .column_spacing(12)
        .row_spacing(12)
        .valign(gtk::Align::Start)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let presets_page = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&adw::Clamp::builder().maximum_size(640).child(&grid).build())
        .build();

    let processing_view = ProcessingView::new();
    let sounds_view = SoundsView::new();

    let stack = adw::ViewStack::new();
    stack.add_titled_with_icon(
        &voice_stack,
        Some("voice"),
        &tr("Voice"),
        "audio-input-microphone-symbolic",
    );
    stack.add_titled_with_icon(
        &presets_page,
        Some("presets"),
        &tr("Presets"),
        "view-grid-symbolic",
    );
    stack.add_titled_with_icon(
        &processing_view.page,
        Some("processing"),
        &tr("Processing"),
        "preferences-other-symbolic",
    );
    stack.add_titled_with_icon(
        &sounds_view.page,
        Some("sounds"),
        &tr("Sounds"),
        "folder-music-symbolic",
    );

    // ── Header bar ────────────────────────────────────────────────────────
    let monitor = gtk::ToggleButton::builder()
        .icon_name("audio-headphones-symbolic")
        .tooltip_text(tr("Monitor Output"))
        .build();
    let mute = gtk::ToggleButton::builder()
        .icon_name("microphone-disabled-symbolic")
        .tooltip_text(tr("Mute"))
        .action_name("win.toggle-mute")
        .build();

    let menu = gio::Menu::new();
    let voices = gio::Menu::new();
    voices.append(Some(&tr("New Voice…")), Some("win.new-voice"));
    voices.append(Some(&tr("Import Voice…")), Some("win.import-voice"));
    voices.append(
        Some(&tr("Download Voice Models…")),
        Some("win.download-models"),
    );
    menu.append_section(None, &voices);
    let options = gio::Menu::new();
    options.append(Some(&tr("Fall Back to Microphone")), Some("win.fall-back"));
    menu.append_section(None, &options);
    let section = gio::Menu::new();
    section.append(Some(&tr("Preferences")), Some("win.preferences"));
    section.append(Some(&tr("Show Welcome Tour")), Some("win.tour"));
    section.append(Some(&tr("About Transmogrify")), Some("app.about"));
    section.append(Some(&tr("Quit")), Some("app.quit"));
    menu.append_section(None, &section);
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text(tr("Main Menu"))
        .primary(true)
        .menu_model(&menu)
        .build();

    let switcher = adw::ViewSwitcher::builder()
        .stack(&stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();
    let header = adw::HeaderBar::builder().title_widget(&switcher).build();
    header.pack_start(&monitor);
    header.pack_start(&mute);
    header.pack_end(&menu_button);
    let switcher_bar = adw::ViewSwitcherBar::builder().stack(&stack).build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    toolbar.add_bottom_bar(&switcher_bar);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&toolbar));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(tr("Transmogrify"))
        .icon_name(transmogrify_core::APP_ID)
        .default_width(760)
        .default_height(760)
        .width_request(360)
        .height_request(520)
        .content(&toasts)
        // Closing hides the window; the virtual microphone keeps working.
        .hide_on_close(true)
        .build();

    // The tabs move to the bottom when the header bar gets too narrow.
    let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        720.0,
        adw::LengthUnit::Sp,
    ));
    narrow.add_setter(&switcher_bar, "reveal", Some(&true.to_value()));
    let title = adw::WindowTitle::new(&tr("Transmogrify"), "");
    narrow.add_setter(&header, "title-widget", Some(&title.to_value()));
    window.add_breakpoint(narrow);

    // Keep the application alive while the window is hidden. The hold is
    // released when the application quits.
    std::mem::forget(app.hold());

    let store = PresetStore::open_default();
    let settings = Settings::load();
    let start_hidden = settings.start_hidden;
    let filter_profiles = Profiles::new();
    let state = Rc::new(State {
        engine: RefCell::new(None),
        pipeline: RefCell::new(None),
        presets: RefCell::new(store.list()),
        active: RefCell::new(store.active()),
        previewing: Cell::new(false),
        start_pending: Cell::new(false),
        store,
        processing: RefCell::new(ChainConfig::load(settings.noise_suppression)),
        filter_profile: RefCell::new(STANDARD.to_string()),
        filter_profiles,
        processing_view,
        sounds: RefCell::new(Soundboard::load_default()),
        playing_sounds: RefCell::default(),
        sounds_view,
        gate_probe: RefCell::default(),
        tray: RefCell::new(None),
        announced: RefCell::new(None),
        settings: RefCell::new(settings),
        osc: RefCell::new(None),
        shortcuts: Shortcuts::default(),
        game_muted: Cell::new(false),
        talking: Cell::new(false),
        speaking: Cell::new(false),
        quiet_ticks: Cell::new(0),
        voice_status: Cell::new(VoiceStatus::Off),
        source: Cell::new(OutputSource::Passthrough),
        ring_level: Cell::new(0.0),
        input_level: Cell::new(0.0),
        processed_level: Cell::new(0.0),
        muted: Cell::new(false),
        previous_line: RefCell::default(),
        current_line: RefCell::default(),
        partial: RefCell::default(),
        hearing: Cell::new(false),
        latency: Cell::new(None),
        translate_warned: Cell::new(None),
        widgets: Widgets {
            window: window.clone(),
            toasts,
            stack,
            grid,
            ring,
            avatar,
            toggle,
            mute: mute.clone(),
            monitor: monitor.clone(),
            name,
            hint,
            previous,
            current,
            footer,
            banner,
            say_box,
            input_row,
        },
        this: std::cell::OnceCell::new(),
    });
    let _ = state.this.set(Rc::downgrade(&state));

    state.widgets.ring.set_draw_func({
        let state = Rc::downgrade(&state);
        move |area, cr, width, height| {
            if let Some(state) = state.upgrade() {
                draw_ring(area, cr, width, height, &state);
            }
        }
    });

    // ── Behaviour ─────────────────────────────────────────────────────────
    let mute_action = gio::SimpleAction::new_stateful("toggle-mute", None, &false.to_variant());
    mute_action.connect_activate({
        let state = state.clone();
        move |_, _| set_muted(&state, !state.muted.get())
    });
    window.add_action(&mute_action);

    monitor.connect_toggled({
        let state = state.clone();
        move |button| {
            let on = button.is_active();
            button.set_tooltip_text(Some(&if on {
                tr("Stop Monitoring")
            } else {
                tr("Monitor Output")
            }));
            if let Some(engine) = state.engine.borrow().as_ref() {
                engine.set_monitoring(on);
            }
        }
    });

    let voice_action = gio::SimpleAction::new("toggle-voice", None);
    voice_action.connect_activate({
        let state = state.clone();
        move |_, _| {
            if state.own_voice() {
                // Nothing to switch to yet.
                state.widgets.stack.set_visible_child_name("presets");
                return;
            }
            let next = match state.source.get() {
                OutputSource::Passthrough if state.voice_status.get() == VoiceStatus::Ready => {
                    OutputSource::Voice
                }
                _ => OutputSource::Passthrough,
            };
            set_source(&state, next);
            refresh(&state);
        }
    });
    window.add_action(&voice_action);

    let new_voice_action = gio::SimpleAction::new("new-voice", None);
    new_voice_action.connect_activate({
        let state = state.clone();
        move |_, _| new_voice::present(&state)
    });
    window.add_action(&new_voice_action);
    presets_view::install_actions(&state);

    let download_action = gio::SimpleAction::new("download-models", None);
    download_action.connect_activate({
        let state = state.clone();
        move |_, _| downloads::present(&state, Wanted::Everything)
    });
    window.add_action(&download_action);
    let filters_action = gio::SimpleAction::new("download-filters", None);
    filters_action.connect_activate({
        let state = state.clone();
        move |_, _| downloads::present(&state, Wanted::Filters)
    });
    window.add_action(&filters_action);
    let qwen_action = gio::SimpleAction::new("download-qwen", None);
    qwen_action.connect_activate({
        let state = state.clone();
        move |_, _| downloads::present(&state, Wanted::Qwen)
    });
    window.add_action(&qwen_action);
    let rvc_action = gio::SimpleAction::new("download-rvc", None);
    rvc_action.connect_activate({
        let state = state.clone();
        move |_, _| downloads::present(&state, Wanted::Rvc)
    });
    window.add_action(&rvc_action);

    let tour_action = gio::SimpleAction::new("tour", None);
    tour_action.connect_activate({
        let state = state.clone();
        move |_, _| tour::present(&state)
    });
    window.add_action(&tour_action);

    let preferences_action = gio::SimpleAction::new("preferences", None);
    preferences_action.connect_activate({
        let state = state.clone();
        move |_, _| preferences::present(&state)
    });
    window.add_action(&preferences_action);

    let fall_back = state.settings.borrow().fall_back_to_microphone;
    let fall_back_action =
        gio::SimpleAction::new_stateful("fall-back", None, &fall_back.to_variant());
    fall_back_action.connect_activate({
        let state = state.clone();
        move |action, _| {
            let on = !state.settings.borrow().fall_back_to_microphone;
            state.settings.borrow_mut().fall_back_to_microphone = on;
            state.settings.borrow().save();
            action.set_state(&on.to_variant());
        }
    });
    window.add_action(&fall_back_action);

    let say = {
        let state = state.clone();
        let entry = say_entry.clone();
        move || {
            let text = entry.text();
            if !text.trim().is_empty() && state.pipeline.borrow().is_some() {
                say(&state, &text);
                entry.set_text("");
            }
        }
    };
    say_entry.connect_activate({
        let say = say.clone();
        move |_| say()
    });
    say_button.connect_clicked(move |_| say());
    phrases::connect(&state, &phrases, &say_entry);

    let control_action = gio::SimpleAction::new("control", Some(glib::VariantTy::STRING));
    control_action.connect_activate({
        let state = state.clone();
        move |_, command| {
            let text = command.and_then(|command| command.str());
            if let Some(command) = text.and_then(OscCommand::from_text) {
                run_command(&state, command);
            }
        }
    });
    window.add_action(&control_action);

    let start_audio = {
        let state = state.clone();
        let voice_stack = voice_stack.clone();
        let error_page = error_page.clone();
        let monitor = monitor.clone();
        move || {
            // Stop the old workers before their audio queues go away.
            state.pipeline.replace(None);
            match AudioEngine::start(audio_config(&state)) {
                Ok(engine) => {
                    engine.set_muted(state.muted.get() || state.game_muted.get());
                    engine.set_mic_open(state.mic_open());
                    engine.set_monitoring(monitor.is_active());
                    sounds_view::configure(&state, &engine);
                    start_pipeline(&state, &engine);
                    state.engine.replace(Some(engine));
                    set_source(&state, OutputSource::Passthrough);
                    voice_stack.set_visible_child_name("live");
                }
                Err(err) => {
                    log::error!("could not start audio: {err:#}");
                    state.engine.replace(None);
                    error_page
                        .set_description(Some(&glib::markup_escape_text(&format!("{err:#}"))));
                    voice_stack.set_visible_child_name("error");
                }
            }
            refresh(&state);
        }
    };
    start_audio();
    retry.connect_clicked({
        let start_audio = start_audio.clone();
        move |_| start_audio()
    });
    let offer_action = gio::SimpleAction::new("offer-restart", None);
    offer_action.connect_activate({
        let toasts = state.widgets.toasts.clone();
        move |_, _| {
            toasts.add_toast(
                adw::Toast::builder()
                    .title(tr("An older version is still running"))
                    .button_label(tr("Restart"))
                    .action_name("app.restart")
                    .timeout(0)
                    .build(),
            );
        }
    });
    window.add_action(&offer_action);

    let restart_action = gio::SimpleAction::new("restart-audio", None);
    restart_action.connect_activate({
        let start_audio = start_audio.clone();
        move |_, _| start_audio()
    });
    window.add_action(&restart_action);
    presets_view::rebuild(&state);
    // The filters of the voice in use.
    let profile = state.profile_of(&state.active.borrow().clone());
    if profile != STANDARD {
        state
            .processing
            .replace(state.filter_profiles.load(&profile, None));
        state.filter_profile.replace(profile);
    }
    processing_view::connect(&state);
    sounds_view::connect(&state);
    start_osc(&state);
    shortcuts::connect(&state);
    apply_tray(&state);
    if !state.settings.borrow().tour_done {
        // Wait until the window is on screen before showing the tour.
        glib::idle_add_local_once({
            let state = state.clone();
            move || tour::present(&state)
        });
    }

    // Stop audio (and remove the virtual microphone) when the app quits.
    app.connect_shutdown({
        let state = state.clone();
        move |_| {
            state.tray.replace(None);
            state.osc.replace(None);
            state.save_filters();
            sounds_view::save(&state);
            state.pipeline.replace(None);
            state.engine.replace(None);
        }
    });

    // Refresh the meters, the ring and the transcript 30 times a second.
    glib::timeout_add_local(Duration::from_millis(33), {
        let state = state.clone();
        let window = window.downgrade();
        let app = app.downgrade();
        move || {
            let Some(window) = window.upgrade() else {
                return glib::ControlFlow::Break;
            };

            if state.start_pending.get() {
                if let Some(engine) = state.engine.borrow().as_ref() {
                    start_pipeline(&state, engine);
                }
                if !state.start_pending.get() {
                    refresh(&state);
                }
            }
            if handle_pipeline_events(&state, app.upgrade().as_ref()) {
                refresh(&state);
            }
            handle_osc_commands(&state);
            handle_tray(&state, app.upgrade().as_ref());
            processing_view::tick(&state);
            sounds_view::tick(&state);

            let engine = state.engine.borrow();
            let Some(engine) = engine.as_ref() else {
                return glib::ControlFlow::Continue;
            };
            let input = meter_value(engine.take_input_peak());
            let microphone = engine.input_name().unwrap_or_default();
            if state.widgets.input_row.subtitle().unwrap_or_default() != microphone {
                state.widgets.input_row.set_subtitle(&microphone);
            }
            let output = meter_value(engine.take_output_peak());
            // The ring and OSC follow the voice, not the soundboard.
            let voice = meter_value(engine.take_voice_peak());
            state.input_level.set(decay(state.input_level.get(), input));
            input_level.set_value(state.processed_level.get());
            output_level.set_value(decay(output_level.value(), output));
            state.ring_level.set(decay(state.ring_level.get(), voice));

            // Tell OSC listeners when the microphone starts and stops
            // carrying sound (about a third of a second of quiet ends it).
            let audible = voice > 0.2;
            state.quiet_ticks.set(if audible {
                0
            } else {
                state.quiet_ticks.get() + 1
            });
            let speaking = audible || (state.speaking.get() && state.quiet_ticks.get() < 10);
            if speaking != state.speaking.replace(speaking) {
                if let Some(osc) = state.osc.borrow().as_ref() {
                    osc.send(&OscStatus::Speaking(speaking));
                }
            }

            // Skip redraws nobody can see.
            if window.is_visible() {
                state.widgets.ring.queue_draw();
                state.widgets.footer.set_label(&footer_text(&state, engine));
            }
            glib::ControlFlow::Continue
        }
    });

    (window, start_hidden)
}

/// Shows or removes the tray icon, as set in Preferences.
pub fn apply_tray(state: &State) {
    if !state.settings.borrow().tray {
        state.tray.replace(None);
        return;
    }
    if state.tray.borrow().is_some() {
        return;
    }
    match Tray::new(tray_state(state)) {
        Ok(tray) => {
            state.tray.replace(Some(tray));
        }
        Err(err) => {
            log::warn!("no tray icon: {err}");
            state.toast(&tr("The tray icon is not available on this desktop"));
        }
    }
}

fn tray_state(state: &State) -> TrayState {
    TrayState {
        muted: state.muted.get(),
        monitoring: state.widgets.monitor.is_active(),
        voice: state.source.get() == OutputSource::Voice,
        can_switch: !state.own_voice(),
        voice_name: state.voice_name(),
        recent: {
            let active = state.active.borrow();
            let settings = state.settings.borrow();
            settings
                .recent_voices
                .iter()
                .filter_map(|key| {
                    let voice = ActiveVoice::parse(key);
                    let name = state.name_of(&voice);
                    (!name.is_empty()).then(|| (key.clone(), name, voice == *active))
                })
                .take(RECENT)
                .collect()
        },
    }
}

/// Keeps the tray icon current and carries out what was clicked there.
fn handle_tray(state: &State, app: Option<&adw::Application>) {
    announce(state, app);
    let mut commands = Vec::new();
    if let Some(tray) = state.tray.borrow_mut().as_mut() {
        tray.update(tray_state(state));
        while let Some(command) = tray.poll() {
            commands.push(command);
        }
    }
    for command in commands {
        match command {
            TrayCommand::ShowWindow => state.widgets.window.present(),
            TrayCommand::Voice(key) => {
                let voice = ActiveVoice::parse(&key);
                if voice != *state.active.borrow() {
                    activate_voice(state, voice);
                }
            }
            TrayCommand::ToggleMute => set_muted(state, !state.muted.get()),
            TrayCommand::ToggleMonitoring => {
                let monitor = &state.widgets.monitor;
                monitor.set_active(!monitor.is_active());
            }
            TrayCommand::ToggleVoice => {
                let _ = WidgetExt::activate_action(&state.widgets.window, "win.toggle-voice", None);
            }
            TrayCommand::Quit => {
                if let Some(app) = app {
                    app.quit();
                }
            }
        }
    }
}

/// Tells with a notification what changed while the window is closed: muting,
/// the voice, or the real voice. One notification replaces the last, so
/// pressing a key repeatedly does not pile them up.
fn announce(state: &State, app: Option<&adw::Application>) {
    let now = tray_state(state);
    let Some(before) = state.announced.replace(Some(now.clone())) else {
        return;
    };
    let hidden = !state.widgets.window.is_visible();
    if before == now || !hidden || !state.settings.borrow().notifications {
        return;
    }
    let Some(app) = app else { return };
    let real = || tr("Your real voice is live");
    let (title, body) = if before.muted != now.muted {
        if now.muted {
            (tr("Muted"), tr("Others hear nothing until you unmute"))
        } else {
            let voice = if now.voice {
                now.voice_name.clone()
            } else {
                real()
            };
            (tr("Unmuted"), voice)
        }
    } else if before.voice_name != now.voice_name || before.voice != now.voice {
        let body = if now.muted {
            tr("Muted")
        } else {
            String::new()
        };
        if now.voice {
            (now.voice_name.clone(), body)
        } else if before.voice_name != now.voice_name {
            (now.voice_name.clone(), real())
        } else {
            (tr("Real Voice"), body)
        }
    } else {
        return;
    };
    let notification = gio::Notification::new(&title);
    if !body.is_empty() {
        notification.set_body(Some(&body));
    }
    let picture = state
        .active_preset()
        .filter(|_| now.voice && !now.muted)
        .and_then(|preset| state.store.icon_path(&preset));
    let icon: gio::Icon = match picture {
        Some(path) => gio::FileIcon::new(&gio::File::for_path(path)).upcast(),
        None if now.muted => gio::ThemedIcon::new("microphone-sensitivity-muted-symbolic").upcast(),
        None => gio::ThemedIcon::new(transmogrify_core::APP_ID).upcast(),
    };
    notification.set_icon(&icon);
    // Not worth a sound or a place in the list for long.
    notification.set_priority(gio::NotificationPriority::Low);
    app.send_notification(Some("status"), &notification);
}

/// Starts speech recognition and the voice backend if a voice is wanted and
/// the speech model is installed; otherwise explains what is missing.
fn start_pipeline(state: &State, engine: &AudioEngine) {
    let banner = &state.widgets.banner;
    let root = models_dir();
    state.start_pending.set(false);
    if state.own_voice() {
        state.voice_status.set(VoiceStatus::Off);
        let missing = !missing_filter_packages(&root).is_empty();
        if missing {
            banner.set_title(&tr("The microphone filters need a small download"));
            banner.set_button_label(Some(&tr("Download…")));
            banner.set_action_name(Some("win.download-filters"));
        }
        banner.set_revealed(missing);
        return;
    }
    state.voice_status.set(VoiceStatus::Unavailable);
    let live = state.live_voice();
    engine.set_live(live.is_some());
    banner.set_action_name(Some("win.download-models"));
    if matches!(live, Some(LiveVoice::Rvc { .. })) && !rvc::installed(&root) {
        banner.set_title(&tr("RVC voices need a download"));
        banner.set_button_label(Some(&tr("Download…")));
        banner.set_action_name(Some("win.download-rvc"));
        banner.set_revealed(true);
        return;
    }
    if live.is_none() && !stt_installed(&root) {
        log::warn!("voice unavailable: no speech model in {}", root.display());
        banner.set_title(&tr("Voice models are not installed yet"));
        banner.set_button_label(Some(&tr("Download…")));
        banner.set_revealed(true);
        return;
    }
    let Some(io) = engine.take_pipeline_io() else {
        // The last one is still stopping.
        state.start_pending.set(true);
        state.voice_status.set(VoiceStatus::Loading);
        banner.set_revealed(false);
        return;
    };
    let is_live = live.is_some();
    let started = match live {
        Some(voice) => Pipeline::start_live(io, &root, voice),
        None => Pipeline::start(io, &root, state.selection()),
    };
    match started {
        Ok(pipeline) => {
            pipeline.set_pause(state.settings.borrow().pause);
            pipeline.listen_for(state.settings.borrow().words.clone());
            pipeline.set_speaking(state.source.get() == OutputSource::Voice);
            state.hearing.set(false);
            state.pipeline.replace(Some(pipeline));
            state.voice_status.set(VoiceStatus::Loading);
            // Everything works, but an update may have brought better models.
            let update = !is_live && !missing_packages(&root).is_empty();
            if update {
                banner.set_title(&tr("New models are available"));
                banner.set_button_label(Some(&tr("Download…")));
            }
            banner.set_revealed(update);
        }
        Err(err) => {
            log::error!("could not start the voice pipeline: {err:#}");
            banner.set_title(&tr("The voice could not be started"));
            banner.set_button_label(None);
            banner.set_revealed(true);
        }
    }
}

/// Unloads speech recognition and the voice if no voice is wanted.
fn stop_unneeded(state: &State) {
    if !state.own_voice() || state.previewing.get() {
        return;
    }
    stop_pipeline(state);
}

fn stop_pipeline(state: &State) {
    state.start_pending.set(false);
    if let Some(pipeline) = state.pipeline.take() {
        if let Some(engine) = state.engine.borrow().as_ref() {
            engine.retire_pipeline(pipeline);
        }
    }
    state.hearing.set(false);
    state.latency.set(None);
}

/// Speaks a test line with `selection` on the user's speakers only. Loads
/// what that takes if no voice is in use; see [`end_preview`]. Returns false
/// if it cannot be done.
pub fn preview(state: &State, text: &str, selection: VoiceSelection) -> bool {
    if state.pipeline.borrow().is_none() && state.own_voice() {
        let io = state
            .engine
            .borrow()
            .as_ref()
            .and_then(|engine| engine.take_pipeline_io());
        let Some(io) = io else {
            return false;
        };
        match Pipeline::start(io, &models_dir(), selection.clone()) {
            Ok(pipeline) => {
                // It stays if the new voice is then used.
                pipeline.set_pause(state.settings.borrow().pause);
                pipeline.listen_for(state.settings.borrow().words.clone());
                state.previewing.set(true);
                state.pipeline.replace(Some(pipeline));
            }
            Err(err) => {
                log::error!("could not start the preview: {err:#}");
                return false;
            }
        }
    }
    match state.pipeline.borrow().as_ref() {
        Some(pipeline) => {
            pipeline.preview(text, selection);
            true
        }
        None => false,
    }
}

/// No more previews are coming.
pub fn end_preview(state: &State) {
    if state.previewing.replace(false) {
        stop_unneeded(state);
    }
}

/// Applies pipeline events to the state. Returns true if anything changed.
fn handle_pipeline_events(state: &State, app: Option<&adw::Application>) -> bool {
    let mut changed = false;
    let mut failed = None;
    let mut lost_voice = false;
    if let Some(pipeline) = state.pipeline.borrow().as_ref() {
        while let Some(event) = pipeline.poll_event() {
            changed = true;
            match event {
                PipelineEvent::Ready => {}
                // Only a preview; the active voice is still none.
                PipelineEvent::VoiceReady if state.own_voice() => {}
                PipelineEvent::VoiceReady => state.voice_status.set(VoiceStatus::Ready),
                PipelineEvent::VoiceFailed(message) => {
                    log::warn!("voice unavailable: {message}");
                    if !state.own_voice() {
                        state.voice_status.set(VoiceStatus::Unavailable);
                    }
                    lost_voice = true;
                    let online = state
                        .active_preset()
                        .is_some_and(|p| matches!(p.voice, PresetVoice::Cloud(_)));
                    state.toast(&if online {
                        // Translators: {} says what went wrong, in English.
                        tr("The online voice cannot be used: {}")
                            .replace("{}", &glib::markup_escape_text(&message))
                    } else if pipeline.is_live() {
                        tr("This voice could not be used on the graphics card")
                    } else {
                        tr("This voice’s model is not installed. Download it from the menu")
                    });
                }
                PipelineEvent::SpeakFailed(message) => {
                    // Translators: {} says what went wrong, in English.
                    state.toast(
                        &tr("The voice could not speak: {}")
                            .replace("{}", &glib::markup_escape_text(&message)),
                    );
                }
                PipelineEvent::TranslateFailed(message) => {
                    // Once in a while is enough: every phrase fails alike.
                    let now = Instant::now();
                    let last = state.translate_warned.replace(Some(now));
                    if last.is_none_or(|last| now - last > Duration::from_secs(30)) {
                        // Translators: {} says what went wrong, in English.
                        state.toast(
                            &tr("Could not translate, so it was said as spoken: {}")
                                .replace("{}", &glib::markup_escape_text(&message)),
                        );
                    }
                }
                PipelineEvent::GraphicsFailed(message) => {
                    log::warn!("the graphics card cannot speak: {message}");
                    state.toast(&tr(
                        "The graphics card could not speak, so the processor does it now",
                    ));
                }
                PipelineEvent::Partial(text) => {
                    state.partial.replace(text);
                }
                PipelineEvent::Hearing(hearing) => state.hearing.set(hearing),
                PipelineEvent::Committed(text) => {
                    osc_send(state, OscStatus::Transcript(text.clone()));
                    let finished = state.current_line.replace(text);
                    state.previous_line.replace(finished);
                    state.partial.borrow_mut().clear();
                }
                PipelineEvent::Spoke { latency, .. } => state.latency.set(Some(latency)),
                PipelineEvent::Delay(delay) => state.latency.set(Some(delay)),
                PipelineEvent::Preview(samples) => {
                    if let Some(engine) = state.engine.borrow().as_ref() {
                        engine.play_preview(&samples);
                    }
                }
                PipelineEvent::Failed(message) => {
                    failed = Some(message);
                    lost_voice = true;
                }
            }
        }
    }

    if lost_voice && state.source.get() == OutputSource::Voice {
        let fall_back = state.settings.borrow().fall_back_to_microphone;
        let notification = if fall_back {
            set_source(state, OutputSource::Passthrough);
            let notification = gio::Notification::new(&tr("Switched to Real Voice"));
            notification.set_body(Some(&tr(
                "The voice stopped working, so your real voice is live",
            )));
            notification
        } else {
            // The virtual microphone goes silent rather than exposing the
            // real voice without being asked to.
            let notification = gio::Notification::new(&tr("Voice Output Paused"));
            notification.set_body(Some(&tr(
                "The voice stopped working, so the microphone is silent",
            )));
            notification
        };
        if let Some(app) = app {
            app.send_notification(Some("voice-failed"), &notification);
        }
        // That says it already.
        state.announced.replace(Some(tray_state(state)));
    }
    if let Some(message) = failed {
        log::error!("voice pipeline failed: {message}");
        let pipeline = state.pipeline.take();
        if let (Some(pipeline), Some(engine)) = (pipeline, state.engine.borrow().as_ref()) {
            engine.retire_pipeline(pipeline);
        }
        state.voice_status.set(if state.own_voice() {
            VoiceStatus::Off
        } else {
            VoiceStatus::Unavailable
        });
    }
    changed
}

/// Mutes or unmutes the virtual microphone.
pub fn set_muted(state: &State, muted: bool) {
    state.muted.set(muted);
    if let Some(action) = state.widgets.window.lookup_action("toggle-mute") {
        if let Some(action) = action.downcast_ref::<gio::SimpleAction>() {
            action.set_state(&muted.to_variant());
        }
    }
    state
        .widgets
        .mute
        .set_tooltip_text(Some(&if muted { tr("Unmute") } else { tr("Mute") }));
    apply_mute(state);
    osc_send(state, OscStatus::Muted(muted));
    state.widgets.ring.queue_draw();
}

/// The microphone is silent if the user muted it here or, with the VRChat
/// profile, in the game.
fn apply_mute(state: &State) {
    if let Some(engine) = state.engine.borrow().as_ref() {
        engine.set_muted(state.muted.get() || state.game_muted.get());
        engine.set_mic_open(state.mic_open());
    }
}

/// Applies a change of the push-to-talk setting.
pub fn apply_talk(state: &State) {
    apply_mute(state);
    refresh(state);
}

/// Opens or shuts the microphone for push-to-talk.
pub fn set_talking(state: &State, talking: bool) {
    if state.talking.replace(talking) != talking {
        apply_mute(state);
        refresh(state);
    }
}

/// (Re)starts OSC with the current settings.
pub fn start_osc(state: &State) {
    state.osc.replace(None);
    state.game_muted.set(false);
    apply_mute(state);
    let settings = state.settings.borrow().osc.clone();
    if !settings.enabled {
        return;
    }
    let wants_query = settings.vrchat && settings.vrchat_query;
    match OscServer::start(settings) {
        Ok(server) => {
            if wants_query && !server.found_by_query() {
                state.toast(&tr(
                    "VRChat cannot find Transmogrify on this network, so it uses port 9001",
                ));
            }
            state.osc.replace(Some(server));
        }
        Err(err) => {
            log::warn!("OSC unavailable: {err:#}");
            state.toast(&tr(
                "OSC could not start: its port is in use by another program",
            ));
        }
    }
}

fn osc_send(state: &State, status: OscStatus) {
    if let Some(osc) = state.osc.borrow().as_ref() {
        osc.send(&status);
    }
}

/// Carries out what other programs asked for over OSC.
fn handle_osc_commands(state: &State) {
    let mut commands = Vec::new();
    if let Some(osc) = state.osc.borrow().as_ref() {
        while let Some(command) = osc.poll_command() {
            commands.push(command);
        }
    }
    for command in commands {
        run_command(state, command);
    }
}

/// Does what another program, a key or the command line asked for.
pub fn run_command(state: &State, command: OscCommand) {
    match command {
        OscCommand::PresetIndex(index) => {
            let voice = match index {
                0 => Some(ActiveVoice::None),
                1 => Some(ActiveVoice::Default),
                _ => state
                    .presets
                    .borrow()
                    .get(index - 2)
                    .map(|p| ActiveVoice::Preset(p.id.clone())),
            };
            if let Some(voice) = voice {
                activate_voice(state, voice);
            }
        }
        OscCommand::PresetName(name) => {
            let wanted = name.to_lowercase();
            let presets = state.presets.borrow().clone();
            let preset = presets
                .iter()
                .find(|p| p.name.to_lowercase() == wanted)
                .or_else(|| presets.iter().find(|p| p.id == name))
                .map(|p| ActiveVoice::Preset(p.id.clone()));
            let voice = preset.or(match wanted.as_str() {
                "none" => Some(ActiveVoice::None),
                "default voice" | "default" => Some(ActiveVoice::Default),
                _ => None,
            });
            if let Some(voice) = voice {
                activate_voice(state, voice);
            }
        }
        OscCommand::Mute(muted) => set_muted(state, muted.unwrap_or(!state.muted.get())),
        OscCommand::UseVoice(voice) => {
            let voice = voice.unwrap_or(state.source.get() == OutputSource::Passthrough);
            let ready = state.voice_status.get() == VoiceStatus::Ready;
            set_source(
                state,
                if voice && ready {
                    OutputSource::Voice
                } else {
                    OutputSource::Passthrough
                },
            );
            refresh(state);
        }
        OscCommand::Say(text) => say(state, &text),
        OscCommand::Phrase(number) => {
            let phrase = number
                .checked_sub(1)
                .and_then(|index| state.settings.borrow().phrases.get(index).cloned());
            if let Some(phrase) = phrase {
                say(state, &phrase.text);
            }
        }
        OscCommand::PhraseId(id) => {
            let phrases = state.settings.borrow().phrases.clone();
            if let Some(phrase) = phrases.iter().find(|p| p.id == id) {
                say(state, &phrase.text);
            }
        }
        OscCommand::Sound(0) => sounds_view::stop_sounds(state),
        OscCommand::Sound(index) => {
            let id = state.sounds.borrow().sounds.get(index - 1).map(|s| s.id);
            if let Some(id) = id {
                sounds_view::play_sound(state, id);
            }
        }
        OscCommand::SoundId(id) => {
            let known = state.sounds.borrow().sounds.iter().any(|s| s.id == id);
            if known {
                sounds_view::play_sound(state, id);
            }
        }
        OscCommand::SoundName(name) => {
            let wanted = name.to_lowercase();
            let id = state
                .sounds
                .borrow()
                .sounds
                .iter()
                .find(|s| s.name.to_lowercase() == wanted)
                .map(|s| s.id);
            if let Some(id) = id {
                sounds_view::play_sound(state, id);
            }
        }
        OscCommand::Music(playing) => sounds_view::set_music_playing(state, playing),
        OscCommand::GameMuted(muted) => {
            state.game_muted.set(muted);
            apply_mute(state);
        }
        OscCommand::Talk(talking) => {
            set_talking(state, talking.unwrap_or(!state.talking.get()));
        }
    }
}

/// Speaks typed text with the active voice and shows it in the transcript.
pub fn say(state: &State, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if state.own_voice() {
        state.toast(&tr("Choose a voice in Presets to speak text"));
        return;
    }
    if state.live_voice().is_some() {
        state.toast(&tr("This voice changes what you say, and cannot read text"));
        return;
    }
    if let Some(pipeline) = state.pipeline.borrow().as_ref() {
        pipeline.say(text);
        state
            .previous_line
            .replace(state.current_line.replace(text.to_string()));
        osc_send(state, OscStatus::Transcript(text.to_string()));
        refresh(state);
    }
}

pub fn set_source(state: &State, source: OutputSource) {
    if state.source.get() != source {
        osc_send(state, OscStatus::UsingVoice(source == OutputSource::Voice));
        // Passthrough does not follow what is said, so show nothing old.
        if source == OutputSource::Passthrough {
            state.previous_line.borrow_mut().clear();
            state.current_line.borrow_mut().clear();
            state.partial.borrow_mut().clear();
        }
    }
    state.source.set(source);
    if let Some(engine) = state.engine.borrow().as_ref() {
        engine.set_source(source);
    }
    if let Some(pipeline) = state.pipeline.borrow().as_ref() {
        pipeline.set_speaking(source == OutputSource::Voice);
    }
}

/// Makes a voice the active one and switches to it.
pub fn activate_voice(state: &State, voice: ActiveVoice) {
    state.store.set_active(&voice);
    {
        let mut settings = state.settings.borrow_mut();
        let recent = &mut settings.recent_voices;
        let key = voice.key().to_string();
        if recent.first() != Some(&key) {
            recent.retain(|known| *known != key);
            recent.insert(0, key);
            // A few more, for presets that are removed.
            recent.truncate(RECENT * 2);
            settings.save();
        }
    }
    state.active.replace(voice);
    crate::filter_profiles_ui::follow_voice(state);
    let none = state.own_voice();
    if none {
        set_source(state, OutputSource::Passthrough);
        stop_unneeded(state);
        if let Some(engine) = state.engine.borrow().as_ref() {
            start_pipeline(state, engine);
        }
    } else {
        let running = match state.pipeline.borrow().as_ref() {
            Some(pipeline) => {
                state.voice_status.set(VoiceStatus::Loading);
                set_voice(state, pipeline)
            }
            None => false,
        };
        state.latency.set(None);
        if !running {
            // One kind of voice makes room for the other.
            stop_pipeline(state);
            if let Some(engine) = state.engine.borrow().as_ref() {
                start_pipeline(state, engine);
            }
        }
        // Selecting a voice means wanting to use it: go live with it.
        if state.voice_status.get() == VoiceStatus::Loading {
            set_source(state, OutputSource::Voice);
        }
    }
    osc_send(state, OscStatus::Preset(state.voice_name()));
    presets_view::rebuild(state);
    sounds_view::voice_changed(state);
    refresh(state);
}

/// Updates everything that depends on the state except the meters.
pub fn refresh(state: &State) {
    sounds_view::show_music(state);
    let widgets = &state.widgets;
    let voice_live = state.source.get() == OutputSource::Voice;
    let preset = state.active_preset();
    let voice_name = state.voice_name();
    let off = state.own_voice();

    if voice_live {
        widgets.name.set_label(&voice_name);
        widgets.avatar.set_text(Some(&voice_name));
        widgets.avatar.set_show_initials(true);
        let texture = preset
            .as_ref()
            .and_then(|p| state.store.icon_path(p))
            .and_then(|path| pictures::load(&path));
        widgets.avatar.set_custom_image(texture.as_ref());
    } else {
        widgets
            .name
            .set_label(&if off { voice_name } else { tr("Passthrough") });
        widgets.avatar.set_text(None);
        widgets.avatar.set_show_initials(false);
        widgets.avatar.set_custom_image(gdk::Paintable::NONE);
    }

    let status = state.voice_status.get();
    widgets.hint.set_label(&match status {
        VoiceStatus::Off => tr("Your real voice, with processing only"),
        VoiceStatus::Ready => tr("Click icon to toggle voice"),
        VoiceStatus::Loading => tr("Loading the voice…"),
        VoiceStatus::Unavailable if voice_live => {
            tr("The voice stopped. Click icon for your real voice")
        }
        VoiceStatus::Unavailable => tr("Your real voice is passed through"),
    });
    widgets.toggle.set_tooltip_text(Some(&if off {
        tr("Choose a Voice")
    } else if voice_live {
        tr("Use Real Voice")
    } else {
        tr("Use Voice")
    }));
    widgets
        .toggle
        .set_sensitive(off || status == VoiceStatus::Ready || voice_live);
    let live = preset.as_ref().is_some_and(Preset::is_live);
    widgets.say_box.set_visible(!off && !live);
    widgets.say_box.set_sensitive(status == VoiceStatus::Ready);

    widgets.previous.set_label(&state.previous_line.borrow());
    let current = glib::markup_escape_text(&state.current_line.borrow());
    // Words appear once a phrase is recognized; until then, dots show that
    // it is being heard.
    let partial = state.partial.borrow();
    let partial = if partial.is_empty() && state.hearing.get() {
        "…"
    } else {
        partial.as_str()
    };
    let partial = glib::markup_escape_text(partial);
    let separator = if current.is_empty() || partial.is_empty() {
        ""
    } else {
        " "
    };
    widgets.current.set_markup(&format!(
        "{current}{separator}<span alpha=\"50%\">{partial}</span>"
    ));
    widgets.ring.queue_draw();
}

fn footer_text(state: &State, engine: &AudioEngine) -> String {
    if engine.input_state() == LinkState::Error || engine.output_state() == LinkState::Error {
        return tr("Audio error, check the microphone");
    }
    if state.muted.get() {
        return tr("Muted");
    }
    if !state.mic_open() {
        return match state.shortcuts.key(TALK) {
            // Translators: {} is a key, such as Ctrl+Space.
            Some(key) => tr("Hold {} to talk").replace("{}", &key),
            None => tr("Push to talk: the microphone is off"),
        };
    }
    match (state.source.get(), state.latency.get()) {
        (OutputSource::Voice, Some(latency)) => {
            // Translators: {} is a number of milliseconds.
            let text = tr("Latency {} ms").replace("{}", &latency.as_millis().to_string());
            if state.settings.borrow().light_mode && state.live_voice().is_none() {
                format!("{text} • {}", tr("Light"))
            } else {
                text
            }
        }
        // Nothing to say while all is well.
        (OutputSource::Voice, None) | (OutputSource::Passthrough, _) => String::new(),
    }
}

/// Audio settings: the microphone chosen in Preferences, unless the
/// `TRANSMOGRIFY_INPUT` environment variable names a PipeWire node.
fn audio_config(state: &State) -> AudioConfig {
    AudioConfig {
        input_target: std::env::var("TRANSMOGRIFY_INPUT")
            .ok()
            .filter(|v| !v.is_empty()),
        input: microphone::Wanted {
            name: state.settings.borrow().input_device.clone(),
            description: state.settings.borrow().input_device_name.clone(),
        },
        processing: state.processing.borrow().clone(),
        ..AudioConfig::default()
    }
}

/// The voice used when no preset is active. The environment can change it:
/// `TRANSMOGRIFY_VOICE` (`zipvoice`, `pocket` or `supertonic`), `TRANSMOGRIFY_SAMPLE`
/// (a WAV file to clone) and `TRANSMOGRIFY_SPEAKER` (a speaker
/// number, Supertonic only).
pub fn default_selection() -> VoiceSelection {
    let model = std::env::var("TRANSMOGRIFY_VOICE")
        .ok()
        .and_then(|id| VoiceModel::from_id(&id))
        .unwrap_or_else(|| CloneEngine::default().model(&models_dir()));
    let mut params = VoiceParams::default();
    if let Some(path) = std::env::var_os("TRANSMOGRIFY_SAMPLE").filter(|v| !v.is_empty()) {
        match ReferenceClip::read(std::path::Path::new(&path)) {
            Ok(clip) => params.reference = Some(std::sync::Arc::new(clip)),
            Err(err) => log::warn!("ignoring TRANSMOGRIFY_SAMPLE: {err:#}"),
        }
    }
    if let Some(speaker) = std::env::var("TRANSMOGRIFY_SPEAKER")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        params.speaker = speaker;
    }
    VoiceSelection { model, params }
}

fn level_bar() -> gtk::LevelBar {
    gtk::LevelBar::builder()
        .min_value(0.0)
        .max_value(1.0)
        .width_request(150)
        .valign(gtk::Align::Center)
        .build()
}

/// Maps a linear peak (0.0 to 1.0) onto a meter position, using a decibel
/// scale from -60 dB to 0 dB so quiet speech is still visible.
pub fn meter_value(peak: f32) -> f64 {
    if peak <= 0.000_01 {
        return 0.0;
    }
    let db = 20.0 * f64::from(peak).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Meters jump up immediately and fall back smoothly.
pub fn decay(previous: f64, current: f64) -> f64 {
    current.max(previous * 0.85)
}

fn draw_ring(
    area: &gtk::DrawingArea,
    cr: &gtk::cairo::Context,
    width: i32,
    height: i32,
    state: &State,
) {
    let (cx, cy) = (f64::from(width) / 2.0, f64::from(height) / 2.0);
    let base = f64::from(AVATAR_SIZE) / 2.0 + 4.0;
    let level = state.ring_level.get();

    if state.muted.get() {
        let fg = area.color();
        cr.set_source_rgba(fg.red().into(), fg.green().into(), fg.blue().into(), 0.2);
        cr.set_line_width(4.0);
        cr.arc(cx, cy, base, 0.0, TAU);
        let _ = cr.stroke();
        return;
    }

    let (r, g, b) = match state.source.get() {
        OutputSource::Passthrough => PASSTHROUGH_RGB,
        OutputSource::Voice => VOICE_RGB,
    };
    // A soft halo that grows with the voice level.
    if level > 0.02 {
        let reach = (f64::from(RING_SIZE) / 2.0 - base - 2.0) * level;
        cr.set_source_rgba(r, g, b, 0.25);
        cr.set_line_width(reach);
        cr.arc(cx, cy, base + reach / 2.0, 0.0, TAU);
        let _ = cr.stroke();
    }
    cr.set_source_rgba(r, g, b, 1.0);
    cr.set_line_width(4.0);
    cr.arc(cx, cy, base, 0.0, TAU);
    let _ = cr.stroke();
}
