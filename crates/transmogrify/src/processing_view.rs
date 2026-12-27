//! The Processing view: filters and plugins for the microphone.
//!
//! Each stage of the chain is a row that opens to its settings. The simple
//! ones come first; the rest is under Advanced.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use transmogrify_core::chain::{
    ChainCommand, ChainConfig, ChainEvent, Recipe, StageConfig, StageStatus,
};
use transmogrify_core::filters::{FilterKind, ParamSpec};
use transmogrify_core::{wav, SAMPLE_RATE};
use transmogrify_plugins::{Param, PluginInfo};

use crate::add_filter;
use crate::i18n::tr;
use crate::window::{decay, meter_value, State};

const VOICE_SECONDS: u32 = 6;
const QUIET_SECONDS: u32 = 2;
/// Plugins can have hundreds of settings; the rest is in their own window.
const MAX_PLUGIN_ROWS: usize = 60;
const FIRST_PLUGIN_ROWS: usize = 6;

/// The widgets of one stage that change while it runs.
struct StageRow {
    row: adw::ExpanderRow,
    summary: String,
    /// Shows how much the stage turns the sound down.
    reduction: gtk::Label,
    /// Restart or download, when the stage does not work.
    fix: gtk::Button,
    /// The level before the stage, for the gate.
    level: Option<gtk::LevelBar>,
    scales: RefCell<HashMap<String, (gtk::Scale, gtk::Label)>>,
    /// Plugin settings by id.
    plugin: RefCell<HashMap<u32, (PluginControl, gtk::Label)>>,
}

#[derive(Clone)]
enum PluginControl {
    Scale(gtk::Scale),
    Switch(gtk::Switch),
}

pub struct ProcessingView {
    pub page: gtk::ScrolledWindow,
    /// The filter profile of the voice in use, and the ids in its list.
    pub(crate) profile: adw::ComboRow,
    pub(crate) profile_ids: RefCell<Vec<String>>,
    recipe: adw::ComboRow,
    enabled: adw::SwitchRow,
    before: gtk::LevelBar,
    after: gtk::LevelBar,
    filters: adw::PreferencesGroup,
    rows: RefCell<HashMap<u32, Rc<StageRow>>>,
    infos: RefCell<HashMap<u32, PluginInfo>>,
    status: RefCell<HashMap<u32, StageStatus>>,
    /// Widgets are being set from the configuration, not by the user.
    pub(crate) syncing: Cell<bool>,
    /// The recorder is in use.
    busy: Cell<bool>,
    save_timer: RefCell<Option<glib::SourceId>>,
}

fn recipe_text(recipe: Recipe) -> (String, String) {
    match recipe {
        Recipe::Clean => (
            tr("Clean Voice"),
            tr("Only removes noise. Good for most microphones"),
        ),
        Recipe::Noisy => (
            tr("Noisy Room"),
            tr("Removes fans, keyboards and rumble, and keeps your volume steady"),
        ),
        Recipe::Company => (
            tr("People Around Me"),
            tr("Keeps only your voice when others talk nearby"),
        ),
        Recipe::Broadcast => (tr("Broadcast"), tr("A full, even sound, as on the radio")),
    }
}

impl ProcessingView {
    pub fn new() -> Self {
        let meter = || {
            gtk::LevelBar::builder()
                .min_value(0.0)
                .max_value(1.0)
                .width_request(150)
                .valign(gtk::Align::Center)
                .build()
        };
        let mut names: Vec<String> = Recipe::ALL.iter().map(|r| recipe_text(*r).0).collect();
        names.push(tr("Custom"));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let recipe = adw::ComboRow::builder()
            .title(tr("Starting Point"))
            .model(&gtk::StringList::new(&names))
            .build();
        let enabled = adw::SwitchRow::builder()
            .title(tr("Process Microphone"))
            .subtitle(tr("Turn off to compare with the plain microphone"))
            .build();
        let profile = adw::ComboRow::builder().title(tr("Filter Profile")).build();
        profile.add_suffix(&crate::filter_profiles_ui::menu_button());
        let start = adw::PreferencesGroup::new();
        start.add(&profile);
        start.add(&recipe);
        start.add(&enabled);

        let (before, after) = (meter(), meter());
        let levels = adw::PreferencesGroup::new();
        for (title, bar) in [
            (tr("Microphone"), &before),
            (tr("After Processing"), &after),
        ] {
            let row = adw::ActionRow::builder().title(title).build();
            row.add_suffix(bar);
            levels.add(&row);
        }

        let add = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label(tr("Add"))
                    .build(),
            )
            .css_classes(["flat"])
            .action_name("win.add-filter")
            .valign(gtk::Align::Center)
            .build();
        let filters = adw::PreferencesGroup::builder()
            .title(tr("Filters"))
            .description(tr("Your voice passes through them from top to bottom"))
            .header_suffix(&add)
            .build();

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(18)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        column.append(&start);
        column.append(&levels);
        column.append(&filters);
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
            profile,
            profile_ids: RefCell::default(),
            recipe,
            enabled,
            before,
            after,
            filters,
            rows: RefCell::default(),
            infos: RefCell::default(),
            status: RefCell::default(),
            syncing: Cell::new(false),
            busy: Cell::new(false),
            save_timer: RefCell::default(),
        }
    }
}

/// Connects the controls that do not belong to a stage.
pub fn connect(state: &Rc<State>) {
    let view = &state.processing_view;
    view.recipe.connect_selected_notify({
        let state = Rc::downgrade(state);
        move |row| {
            let Some(state) = state.upgrade() else {
                return;
            };
            if state.processing_view.syncing.get() {
                return;
            }
            let old = state.processing.borrow().clone();
            match Recipe::ALL.get(row.selected() as usize) {
                Some(recipe) => state.processing.borrow_mut().use_recipe(*recipe),
                None => state.processing.borrow_mut().use_own(),
            }
            if state.processing.borrow().stages == old.stages {
                // Only the name changed.
                changed(&state);
                return;
            }
            // Which rows were open says nothing about the new filters.
            for row in state.processing_view.rows.borrow().values() {
                row.row.set_expanded(false);
            }
            replaced(&state, &old);
            // Voice Lock works much better with a recording, so show where
            // to make it.
            let lock = state.processing.borrow().stages.iter().find_map(|s| {
                (s.kind == FilterKind::VoiceLock && s.sample.is_none()).then_some(s.id)
            });
            if let Some(id) = lock {
                reveal(&state, id);
            }
            offer_undo(&state, old, &tr("Filters replaced"));
        }
    });
    view.enabled.connect_active_notify({
        let state = Rc::downgrade(state);
        move |row| {
            let Some(state) = state.upgrade() else {
                return;
            };
            if !state.processing_view.syncing.get() {
                state.processing.borrow_mut().enabled = row.is_active();
                changed(&state);
            }
        }
    });

    let add = gio::SimpleAction::new("add-filter", None);
    add.connect_activate({
        let state = state.clone();
        move |_, _| add_filter::present(&state)
    });
    state.widgets.window.add_action(&add);
    crate::filter_profiles_ui::connect(state);
    rebuild(state);
}

/// Applies a different set of filters. `old` is what was there before.
pub(crate) fn replaced(state: &Rc<State>, old: &ChainConfig) {
    let kept: HashSet<u32> = state
        .processing
        .borrow()
        .stages
        .iter()
        .filter(|new| {
            old.stages
                .iter()
                .any(|o| o.id == new.id && o.kind == new.kind && o.plugin == new.plugin)
        })
        .map(|stage| stage.id)
        .collect();
    // An id can stand for another filter now.
    let view = &state.processing_view;
    view.infos.borrow_mut().retain(|id, _| kept.contains(id));
    view.status.borrow_mut().retain(|id, _| kept.contains(id));
    changed(state);
    rebuild(state);
}

/// Sends the configuration to the audio side and saves it soon.
pub fn changed(state: &Rc<State>) {
    if let Some(engine) = state.engine.borrow().as_ref() {
        engine.chain_command(ChainCommand::Configure(state.processing.borrow().clone()));
    }
    sync_recipe(state);
    save_soon(state);
}

/// Sliders change many times a second; write the file once they rest.
fn save_soon(state: &Rc<State>) {
    let timer = glib::timeout_add_local_once(Duration::from_millis(700), {
        let state = Rc::downgrade(state);
        move || {
            if let Some(state) = state.upgrade() {
                state.processing_view.save_timer.replace(None);
                state.save_filters();
            }
        }
    });
    if let Some(old) = state.processing_view.save_timer.replace(Some(timer)) {
        old.remove();
    }
}

/// Shows which starting point the filters still match.
fn sync_recipe(state: &State) {
    let view = &state.processing_view;
    let config = state.processing.borrow();
    let matching = config
        .recipe()
        .and_then(|recipe| Recipe::ALL.iter().position(|r| *r == recipe));
    let was = view.syncing.replace(true);
    view.recipe
        .set_selected(matching.unwrap_or(Recipe::ALL.len()) as u32);
    view.recipe.set_subtitle(&match matching {
        Some(index) => recipe_text(Recipe::ALL[index]).1,
        None => tr("Your own filters. Change them below"),
    });
    view.enabled.set_active(config.enabled);
    view.syncing.set(was);
}

fn offer_undo(state: &Rc<State>, old: ChainConfig, message: &str) {
    let toast = adw::Toast::builder()
        .title(message)
        .button_label(tr("Undo"))
        .build();
    let profile = state.filter_profile.borrow().clone();
    toast.connect_button_clicked({
        let state = Rc::downgrade(state);
        move |_| {
            // The filters of another profile are shown now.
            if let Some(state) = state
                .upgrade()
                .filter(|s| *s.filter_profile.borrow() == profile)
            {
                let undone = state.processing.replace(old.clone());
                replaced(&state, &undone);
            }
        }
    });
    state.widgets.toasts.add_toast(toast);
}

/// Shows the stages as they are configured now.
pub fn rebuild(state: &Rc<State>) {
    let view = &state.processing_view;
    let mut open = HashSet::new();
    for (id, old) in view.rows.borrow_mut().drain() {
        if old.row.is_expanded() {
            open.insert(id);
        }
        view.filters.remove(&old.row);
    }
    let config = state.processing.borrow().clone();
    view.syncing.set(true);
    for stage in &config.stages {
        let row = stage_row(state, stage);
        row.row
            .set_expanded(stage.enabled && open.contains(&stage.id));
        view.filters.add(&row.row);
        view.rows.borrow_mut().insert(stage.id, row);
    }
    view.syncing.set(false);
    for stage in &config.stages {
        show_plugin(state, stage.id);
        show_status(state, stage.id);
    }
    view.filters
        .set_description(Some(&if config.stages.is_empty() {
            tr("None yet. Add one, or pick a starting point")
        } else {
            tr("Your voice passes through them from top to bottom")
        }));
    sync_recipe(state);
}

/// Opens a stage that was just added.
pub fn reveal(state: &State, id: u32) {
    if let Some(row) = state.processing_view.rows.borrow().get(&id) {
        row.row.set_expanded(true);
        row.row.grab_focus();
    }
}

fn stage_row(state: &Rc<State>, stage: &StageConfig) -> Rc<StageRow> {
    let id = stage.id;
    let kind = stage.kind;
    let (title, summary) = match &stage.plugin {
        Some(plugin) => {
            let mut about = vec![plugin.format.label().to_string()];
            if plugin.is_bridged() {
                about.push(tr("Windows plugin"));
            }
            if !plugin.vendor.is_empty() {
                about.push(plugin.vendor.clone());
            }
            (plugin.name.clone(), about.join(" • "))
        }
        None => (tr(kind.name()), tr(kind.summary())),
    };
    let row = adw::ExpanderRow::builder()
        .title(glib::markup_escape_text(&title))
        .subtitle(glib::markup_escape_text(&summary))
        .show_enable_switch(true)
        .enable_expansion(stage.enabled)
        .build();
    row.connect_enable_expansion_notify({
        let state = Rc::downgrade(state);
        move |row| {
            let Some(state) = state.upgrade() else {
                return;
            };
            if state.processing_view.syncing.get() {
                return;
            }
            if let Some(stage) = state.processing.borrow_mut().stage_mut(id) {
                stage.enabled = row.enables_expansion();
            }
            changed(&state);
            show_status(&state, id);
        }
    });

    let reduction = gtk::Label::builder()
        .css_classes(["caption", "dimmed", "numeric"])
        .width_chars(6)
        .xalign(1.0)
        .tooltip_text(tr("How much it changes the volume right now"))
        .build();
    let fix = gtk::Button::builder()
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    fix.connect_clicked({
        let state = Rc::downgrade(state);
        move |_| {
            let Some(state) = state.upgrade() else {
                return;
            };
            if kind == FilterKind::Plugin {
                if let Some(engine) = state.engine.borrow().as_ref() {
                    engine.chain_command(ChainCommand::Restart(id));
                }
            } else {
                let _ =
                    WidgetExt::activate_action(&state.widgets.window, "win.download-filters", None);
            }
        }
    });
    row.add_suffix(&reduction);
    row.add_suffix(&fix);
    row.add_suffix(&stage_menu(state, id));
    reorderable(state, &row, id);

    let this = StageRow {
        row,
        summary,
        reduction,
        fix,
        level: (kind == FilterKind::Gate).then(|| {
            gtk::LevelBar::builder()
                .min_value(0.0)
                .max_value(1.0)
                .width_request(150)
                .valign(gtk::Align::Center)
                .build()
        }),
        scales: RefCell::default(),
        plugin: RefCell::default(),
    };

    if let Some(level) = &this.level {
        this.row.add_row(&gate_row(state, id, level));
    }
    if kind == FilterKind::VoiceLock {
        this.row.add_row(&voice_row(state, stage));
    }
    let mut advanced = Vec::new();
    for spec in kind.params() {
        let control = param_row(state, stage, spec, &this);
        if spec.advanced {
            advanced.push(control);
        } else {
            this.row.add_row(&control);
        }
    }
    fold(&this.row, &tr("Advanced"), advanced);
    Rc::new(this)
}

/// Adds rows that stay hidden until asked for. An expander row inside
/// another one always draws its arrow as if it were open.
fn fold(owner: &adw::ExpanderRow, title: &str, rows: Vec<gtk::Widget>) {
    if rows.is_empty() {
        return;
    }
    let arrow = gtk::Image::from_icon_name("pan-end-symbolic");
    let toggle = adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .activatable(true)
        .build();
    toggle.add_suffix(&arrow);
    owner.add_row(&toggle);
    for row in &rows {
        row.set_visible(false);
        owner.add_row(row);
    }
    toggle.connect_activated(move |_| {
        let show = !rows[0].get_visible();
        arrow.set_icon_name(Some(if show {
            "pan-down-symbolic"
        } else {
            "pan-end-symbolic"
        }));
        for row in &rows {
            row.set_visible(show);
        }
    });
}

/// Moves a filter by dragging its handle onto another, or with Alt+Up and
/// Alt+Down.
fn reorderable(state: &Rc<State>, row: &adw::ExpanderRow, id: u32) {
    let handle = gtk::Image::builder()
        .icon_name("list-drag-handle-symbolic")
        .css_classes(["dimmed"])
        .tooltip_text(tr("Drag to change the order"))
        .build();
    row.add_prefix(&handle);
    let drag = gtk::DragSource::new();
    drag.set_actions(gdk::DragAction::MOVE);
    drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&id.to_value())));
    drag.connect_drag_begin({
        let row = row.downgrade();
        move |drag, _| {
            if let Some(row) = row.upgrade() {
                let picture = gtk::WidgetPaintable::new(Some(&row));
                drag.set_icon(Some(&picture), 24, 24);
            }
        }
    });
    handle.add_controller(drag);

    let drop = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
    drop.connect_drop({
        let state = Rc::downgrade(state);
        let row = row.downgrade();
        move |_, value, _, y| {
            let (Some(state), Some(row), Ok(moved)) =
                (state.upgrade(), row.upgrade(), value.get::<u32>())
            else {
                return false;
            };
            if moved == id {
                return false;
            }
            let Some(at) = state
                .processing
                .borrow()
                .stages
                .iter()
                .position(|s| s.id == id)
            else {
                return false;
            };
            // The top half of a row puts it before, the bottom half after.
            let to = if y < f64::from(row.height()) / 2.0 {
                at
            } else {
                at + 1
            };
            move_stage(&state, moved, to);
            true
        }
    });
    row.add_controller(drop);

    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let state = Rc::downgrade(state);
        move |_, key, _, modifiers| {
            let later = match key {
                gdk::Key::Up => false,
                gdk::Key::Down => true,
                _ => return glib::Propagation::Proceed,
            };
            if !modifiers.contains(gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            if let Some(state) = state.upgrade() {
                state.processing.borrow_mut().shift(id, later);
                changed(&state);
                rebuild(&state);
                reveal_focus(&state, id);
            }
            glib::Propagation::Stop
        }
    });
    row.add_controller(keys);
}

fn move_stage(state: &Rc<State>, id: u32, to: usize) {
    // Not while the drop is still being handled: its row is replaced.
    let state = Rc::downgrade(state);
    glib::idle_add_local_once(move || {
        if let Some(state) = state.upgrade() {
            state.processing.borrow_mut().move_to(id, to);
            changed(&state);
            rebuild(&state);
        }
    });
}

/// Keeps the keyboard on a filter that moved.
fn reveal_focus(state: &State, id: u32) {
    if let Some(row) = state.processing_view.rows.borrow().get(&id) {
        row.row.grab_focus();
    }
}

fn stage_menu(state: &Rc<State>, id: u32) -> gtk::MenuButton {
    let actions = gio::SimpleActionGroup::new();
    let add = |name: &str, enabled: bool, run: fn(&Rc<State>, u32)| {
        let action = gio::SimpleAction::new(name, None);
        action.set_enabled(enabled);
        let state = Rc::downgrade(state);
        action.connect_activate(move |_, _| {
            // Wait for the menu to close: its row is about to be replaced.
            let state = state.clone();
            glib::idle_add_local_once(move || {
                if let Some(state) = state.upgrade() {
                    run(&state, id);
                }
            });
        });
        actions.add_action(&action);
    };
    add("reset", true, |state, id| {
        let old = state.processing.borrow().clone();
        if let Some(stage) = state.processing.borrow_mut().stage_mut(id) {
            stage.params.clear();
            stage.state = None;
            if stage.kind == FilterKind::Compressor {
                let amount = stage.kind.value(&stage.params, "amount");
                stage.kind.set(&mut stage.params, "amount", amount);
            }
        }
        changed(state);
        if let Some(engine) = state.engine.borrow().as_ref() {
            // Plugins take their defaults when they start.
            engine.chain_command(ChainCommand::Restart(id));
        }
        rebuild(state);
        offer_undo(state, old, &tr("Settings reset"));
    });
    add("remove", true, |state, id| {
        let old = state.processing.borrow().clone();
        state.processing.borrow_mut().remove(id);
        state.processing_view.infos.borrow_mut().remove(&id);
        state.processing_view.status.borrow_mut().remove(&id);
        changed(state);
        rebuild(state);
        offer_undo(state, old, &tr("Filter removed"));
    });
    let menu = gio::Menu::new();
    menu.append(Some(&tr("Reset Settings")), Some("stage.reset"));
    menu.append(Some(&tr("Remove")), Some("stage.remove"));
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(tr("More"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .menu_model(&menu)
        .build();
    button.insert_action_group("stage", Some(&actions));
    button
}

/// Value and unit, like "-12 dB" or "2.5 : 1".
fn value_text(spec: &ParamSpec, value: f32) -> String {
    let digits = usize::from(spec.step < 1.0);
    match spec.unit {
        "" => format!("{value:.digits$}"),
        ":1" => format!("{value:.digits$} : 1"),
        "dB" if spec.min < 0.0 && value > 0.0 => format!("+{value:.digits$} dB"),
        unit => format!("{value:.digits$} {unit}"),
    }
}

/// Many plugins print values like "10.000000"; two decimals are enough.
fn tidy(text: &str) -> String {
    let text = text.trim();
    let end = text
        .find(|c: char| !matches!(c, '0'..='9' | '.' | '-' | '+'))
        .unwrap_or(text.len());
    let (number, rest) = text.split_at(end);
    match (number.split_once('.'), number.parse::<f64>()) {
        (Some((_, decimals)), Ok(value)) if decimals.len() > 2 => {
            let short = format!("{value:.2}");
            let short = short.trim_end_matches('0').trim_end_matches('.');
            format!("{}{rest}", if short == "-0" { "0" } else { short })
        }
        _ => text.to_string(),
    }
}

/// A title, a slider and the current value.
pub fn slider_row(title: &str, help: &str) -> (adw::ActionRow, gtk::Scale, gtk::Label) {
    let scale = gtk::Scale::builder()
        .orientation(gtk::Orientation::Horizontal)
        .width_request(180)
        .valign(gtk::Align::Center)
        .draw_value(false)
        .build();
    // Scrolling the page over a slider must not change it.
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
    scroll.connect_scroll(|controller, _, dy| {
        if let Some(page) = controller
            .widget()
            .and_then(|widget| widget.ancestor(gtk::ScrolledWindow::static_type()))
            .and_downcast::<gtk::ScrolledWindow>()
        {
            let adjustment = page.vadjustment();
            adjustment.set_value(adjustment.value() + dy * 50.0);
        }
        glib::Propagation::Stop
    });
    scale.add_controller(scroll);
    let value = gtk::Label::builder()
        .css_classes(["numeric", "dimmed"])
        .width_chars(8)
        .max_width_chars(10)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .xalign(1.0)
        .build();
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .subtitle(glib::markup_escape_text(help))
        .build();
    row.add_suffix(&scale);
    row.add_suffix(&value);
    (row, scale, value)
}

fn param_row(
    state: &Rc<State>,
    stage: &StageConfig,
    spec: &'static ParamSpec,
    owner: &StageRow,
) -> gtk::Widget {
    let (id, kind) = (stage.id, stage.kind);
    let current = kind.value(&stage.params, spec.key);
    let weak = Rc::downgrade(state);
    let set = move |value: f32| {
        let Some(state) = weak.upgrade() else {
            return;
        };
        if state.processing_view.syncing.get() {
            return;
        }
        if let Some(stage) = state.processing.borrow_mut().stage_mut(id) {
            kind.set(&mut stage.params, spec.key, value);
        }
        changed(&state);
        sync_scales(&state, id);
    };

    if !spec.choices.is_empty() {
        let names: Vec<String> = spec.choices.iter().map(|choice| tr(choice)).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let row = adw::ComboRow::builder()
            .title(tr(spec.name))
            .subtitle(tr(spec.help))
            .model(&gtk::StringList::new(&names))
            .selected(current as u32)
            .build();
        row.connect_selected_notify(move |row| set(row.selected() as f32));
        return row.upcast();
    }

    let help = if spec.help.is_empty() {
        String::new()
    } else {
        tr(spec.help)
    };
    let (row, scale, value) = slider_row(&tr(spec.name), &help);
    scale.set_range(spec.min.into(), spec.max.into());
    scale.set_increments(spec.step.into(), f64::from(spec.step) * 5.0);
    scale.set_value(current.into());
    // A notch at the default helps finding the way back.
    if spec.min < 0.0 && spec.max > 0.0 && spec.default == 0.0 {
        scale.add_mark(0.0, gtk::PositionType::Bottom, None);
    }
    value.set_label(&value_text(spec, current));
    scale.connect_value_changed({
        let value = value.clone();
        move |scale| {
            let steps = (scale.value() as f32 / spec.step).round();
            let rounded = steps * spec.step;
            value.set_label(&value_text(spec, rounded));
            set(rounded);
        }
    });
    owner
        .scales
        .borrow_mut()
        .insert(spec.key.to_string(), (scale, value));
    row.upcast()
}

/// Moves the sliders to the configured values (a simple control can change
/// the advanced ones).
fn sync_scales(state: &State, id: u32) {
    let view = &state.processing_view;
    let rows = view.rows.borrow();
    let mut config = state.processing.borrow_mut();
    let (Some(row), Some(stage)) = (rows.get(&id), config.stage_mut(id)) else {
        return;
    };
    let was = view.syncing.replace(true);
    for (key, (scale, _)) in row.scales.borrow().iter() {
        let value = f64::from(stage.kind.value(&stage.params, key));
        if (scale.value() - value).abs() > 1e-3 && !scale.has_focus() {
            scale.set_value(value);
        }
    }
    view.syncing.set(was);
}

// ── Things that record ──────────────────────────────────────────────────────

/// Records for some seconds, counting down, then calls `done`.
fn record(
    state: &Rc<State>,
    seconds: u32,
    tick: impl Fn(u32) + 'static,
    done: impl FnOnce(&Rc<State>, Vec<f32>) + 'static,
) {
    let view = &state.processing_view;
    let recording = state
        .engine
        .borrow()
        .as_ref()
        .is_some_and(|engine| engine.is_recording());
    if recording || view.busy.replace(true) {
        return;
    }
    match state.engine.borrow().as_ref() {
        Some(engine) => engine.start_recording(),
        None => {
            view.busy.set(false);
            return;
        }
    }
    tick(seconds);
    let left = Cell::new(seconds);
    let done = Cell::new(Some(done));
    let state = Rc::downgrade(state);
    glib::timeout_add_seconds_local(1, move || {
        let Some(state) = state.upgrade() else {
            return glib::ControlFlow::Break;
        };
        left.set(left.get() - 1);
        if left.get() > 0 {
            tick(left.get());
            return glib::ControlFlow::Continue;
        }
        let samples = state
            .engine
            .borrow()
            .as_ref()
            .map(|engine| engine.stop_recording())
            .unwrap_or_default();
        state.processing_view.busy.set(false);
        if let Some(done) = done.take() {
            done(&state, samples);
        }
        glib::ControlFlow::Break
    });
}

/// The level before the gate, and a button that finds the right threshold.
fn gate_row(state: &Rc<State>, id: u32, level: &gtk::LevelBar) -> adw::ActionRow {
    let button = gtk::Button::builder()
        .label(tr("Set for Me"))
        .tooltip_text(tr("Listens to your room and picks the right setting"))
        .valign(gtk::Align::Center)
        .build();
    let row = adw::ActionRow::builder().title(tr("Level Now")).build();
    row.add_suffix(level);
    row.add_suffix(&button);
    button.connect_clicked({
        let (state, row) = (Rc::downgrade(state), row.clone());
        move |button| {
            let Some(upgraded) = state.upgrade() else {
                return;
            };
            button.set_sensitive(false);
            row.set_subtitle(&tr("Stay quiet for a moment…"));
            let loudest = Rc::new(Cell::new(0f32));
            let ticks = Rc::new(Cell::new(0));
            upgraded.gate_probe.replace(Some((id, loudest.clone())));
            glib::timeout_add_seconds_local(1, {
                let (state, row, button) = (state.clone(), row.clone(), button.clone());
                move || {
                    ticks.set(ticks.get() + 1);
                    if ticks.get() < QUIET_SECONDS {
                        return glib::ControlFlow::Continue;
                    }
                    button.set_sensitive(true);
                    row.set_subtitle("");
                    if let Some(state) = state.upgrade() {
                        state.gate_probe.replace(None);
                        let noise = 20.0 * loudest.get().max(1e-5).log10();
                        let threshold = (noise + 6.0).round().clamp(-70.0, -15.0);
                        let found = state
                            .processing
                            .borrow_mut()
                            .stage_mut(id)
                            .is_some_and(|s| {
                                s.kind.set(&mut s.params, "threshold", threshold);
                                true
                            });
                        if found {
                            changed(&state);
                            sync_scales(&state, id);
                            state.toast(&tr("Noise gate set for your room"));
                        }
                    }
                    glib::ControlFlow::Break
                }
            });
        }
    });
    row
}

/// Whose voice Voice Lock keeps.
fn voice_row(state: &Rc<State>, stage: &StageConfig) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr("Your Voice"))
        .subtitle(if stage.sample.is_some() {
            tr("Uses your recording")
        } else {
            tr("Record yourself so it knows which voice to keep")
        })
        .build();
    let button = gtk::Button::builder()
        .label(if stage.sample.is_some() {
            tr("Record Again")
        } else {
            tr("Record")
        })
        .valign(gtk::Align::Center)
        .build();
    if stage.sample.is_some() {
        let forget = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text(tr("Forget the Recording"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        forget.connect_clicked({
            let state = Rc::downgrade(state);
            move |_| set_voice_sample(&state, None)
        });
        row.add_suffix(&forget);
    }
    row.add_suffix(&button);
    button.connect_clicked({
        let (state, row) = (Rc::downgrade(state), row.clone());
        move |button| {
            let Some(state) = state.upgrade() else {
                return;
            };
            if state.processing_view.busy.get() {
                return;
            }
            button.set_sensitive(false);
            let row = row.clone();
            record(
                &state,
                VOICE_SECONDS,
                move |left| {
                    row.set_subtitle(
                        // Translators: {} is a number of seconds.
                        &tr("Talk normally, alone… {}").replace("{}", &left.to_string()),
                    );
                },
                move |state, samples| save_voice_sample(state, &samples),
            );
        }
    });
    row
}

fn save_voice_sample(state: &Rc<State>, samples: &[f32]) {
    let peak = samples.iter().fold(0f32, |peak, s| peak.max(s.abs()));
    if peak < 0.01 {
        state.toast(&tr("Nothing was heard. Check the microphone"));
        rebuild(state);
        return;
    }
    // A new name each time, so the change is noticed.
    let folder = glib::user_data_dir().join("transmogrify");
    let name = format!(
        "voice-lock-{}.wav",
        glib::real_time().unsigned_abs() / 1_000_000
    );
    let path = folder.join(name);
    let saved = std::fs::create_dir_all(&folder)
        .map_err(Into::into)
        .and_then(|()| wav::write(&path, samples, SAMPLE_RATE));
    match saved {
        Ok(()) => set_voice_sample(&Rc::downgrade(state), Some(path)),
        Err(err) => {
            log::error!("could not save the voice sample: {err:#}");
            state.toast(&tr("The recording could not be saved"));
            rebuild(state);
        }
    }
}

fn set_voice_sample(state: &std::rc::Weak<State>, sample: Option<std::path::PathBuf>) {
    let Some(state) = state.upgrade() else {
        return;
    };
    let old = state.processing.borrow_mut().set_voice(sample);
    if let Some(old) = old {
        let _ = std::fs::remove_file(old);
    }
    changed(&state);
    glib::idle_add_local_once(move || rebuild(&state));
}

// ── Plugins ─────────────────────────────────────────────────────────────────

/// Adds a loaded plugin's settings to its row.
fn show_plugin(state: &Rc<State>, id: u32) {
    let view = &state.processing_view;
    let infos = view.infos.borrow();
    let rows = view.rows.borrow();
    let (Some(info), Some(row)) = (infos.get(&id), rows.get(&id)) else {
        return;
    };
    if info.has_editor {
        let open = gtk::Button::builder()
            .label(tr("Open"))
            .valign(gtk::Align::Center)
            .build();
        open.connect_clicked({
            let state = Rc::downgrade(state);
            move |_| {
                if let Some(state) = state.upgrade() {
                    if let Some(engine) = state.engine.borrow().as_ref() {
                        engine.chain_command(ChainCommand::OpenEditor(id));
                    }
                }
            }
        });
        let window = adw::ActionRow::builder()
            .title(tr("Plugin Window"))
            .subtitle(tr("The plugin’s own controls"))
            .activatable_widget(&open)
            .build();
        window.add_suffix(&open);
        row.row.add_row(&window);
    }
    let mut more = Vec::new();
    for (index, param) in info.params.iter().take(MAX_PLUGIN_ROWS).enumerate() {
        let control = plugin_param_row(state, id, param, row);
        if index < FIRST_PLUGIN_ROWS {
            row.row.add_row(&control);
        } else {
            more.push(control);
        }
    }
    fold(&row.row, &tr("More Settings"), more);
}

fn plugin_param_row(state: &Rc<State>, id: u32, param: &Param, owner: &StageRow) -> gtk::Widget {
    let param_id = param.id;
    let weak = Rc::downgrade(state);
    let set = move |value: f64| {
        let Some(state) = weak.upgrade() else {
            return;
        };
        if state.processing_view.syncing.get() {
            return;
        }
        if let Some(engine) = state.engine.borrow().as_ref() {
            engine.chain_command(ChainCommand::SetPluginParam(id, param_id, value));
        };
    };
    let (row, control, text) = if param.steps == 1 {
        let (min, max) = (param.min, param.max);
        let switch = gtk::Switch::builder()
            .valign(gtk::Align::Center)
            .active(param.value > (min + max) / 2.0)
            .build();
        switch.connect_active_notify(move |s| set(if s.is_active() { max } else { min }));
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&param.name))
            .activatable_widget(&switch)
            .build();
        row.add_suffix(&switch);
        (row, PluginControl::Switch(switch), gtk::Label::new(None))
    } else {
        let (row, scale, text) = slider_row(&param.name, "");
        let range = (param.max - param.min).max(1e-9);
        scale.set_range(param.min, param.min + range);
        let step = if param.steps > 1 {
            range / f64::from(param.steps)
        } else {
            range / 100.0
        };
        scale.set_increments(step, step * 10.0);
        scale.set_value(param.value);
        text.set_label(&tidy(&param.text));
        let (min, steps) = (param.min, param.steps);
        scale.connect_value_changed(move |scale| {
            let value = scale.value();
            set(if steps > 1 {
                min + ((value - min) / step).round() * step
            } else {
                value
            });
        });
        (row, PluginControl::Scale(scale), text)
    };
    owner.plugin.borrow_mut().insert(param_id, (control, text));
    row.upcast()
}

fn show_status(state: &State, id: u32) {
    let view = &state.processing_view;
    let rows = view.rows.borrow();
    let Some(row) = rows.get(&id) else {
        return;
    };
    let on = state
        .processing
        .borrow_mut()
        .stage_mut(id)
        .is_some_and(|stage| stage.enabled);
    let status = view.status.borrow().get(&id).cloned();
    let failed = on && matches!(status, Some(StageStatus::Failed(_)));
    let is_plugin = row.summary != tr(FilterKind::Plugin.summary())
        && state
            .processing
            .borrow_mut()
            .stage_mut(id)
            .is_some_and(|stage| stage.kind == FilterKind::Plugin);
    let subtitle = match status {
        Some(StageStatus::Loading) if on => tr("Starting…"),
        Some(StageStatus::Slow) if on => {
            tr("Your computer cannot keep up with it right now, so your voice goes out without it")
        }
        // Translators: {} is what went wrong.
        Some(StageStatus::Failed(message)) if on => tr("Not working: {}").replace("{}", &message),
        _ => row.summary.clone(),
    };
    row.row.set_subtitle(&glib::markup_escape_text(&subtitle));
    row.fix.set_visible(failed);
    row.fix.set_label(&if is_plugin {
        tr("Restart")
    } else {
        tr("Download…")
    });
}

/// Applies what the audio side reports and moves the meters. Called about
/// 30 times a second.
pub fn tick(state: &Rc<State>) {
    let mut events = Vec::new();
    if let Some(engine) = state.engine.borrow().as_ref() {
        while let Some(event) = engine.poll_chain_event() {
            events.push(event);
        }
    }
    for event in events {
        handle(state, event);
    }

    let view = &state.processing_view;
    let engine = state.engine.borrow();
    let Some(engine) = engine.as_ref() else {
        return;
    };
    let after = meter_value(engine.take_processed_peak());
    state
        .processed_level
        .set(decay(state.processed_level.get(), after));
    let probe = state.gate_probe.borrow().clone();
    let visible = view.page.is_mapped();
    if !visible && probe.is_none() {
        return;
    }
    view.before.set_value(state.input_level.get());
    view.after.set_value(state.processed_level.get());
    for (id, row) in view.rows.borrow().iter() {
        let levels = engine.take_stage_levels(*id);
        if let Some((_, loudest)) = probe.as_ref().filter(|(wanted, _)| wanted == id) {
            loudest.set(loudest.get().max(levels.input));
        }
        if let Some(bar) = &row.level {
            bar.set_value(decay(bar.value(), meter_value(levels.input)));
        }
        let text = if levels.reduction.abs() >= 1.0
            && levels.input > 1e-4
            && row.row.enables_expansion()
        {
            format!("{:+.0} dB", -levels.reduction.clamp(-99.0, 99.0))
        } else {
            String::new()
        };
        if row.reduction.label() != text {
            row.reduction.set_label(&text);
        }
    }
}

fn handle(state: &Rc<State>, event: ChainEvent) {
    let view = &state.processing_view;
    match event {
        ChainEvent::Status(id, status) => {
            view.status.borrow_mut().insert(id, status);
            show_status(state, id);
        }
        ChainEvent::Plugin(id, info) => {
            view.infos.borrow_mut().insert(id, info);
            rebuild(state);
        }
        ChainEvent::Values(id, values) => {
            if let Some(info) = view.infos.borrow_mut().get_mut(&id) {
                for (param, value, text) in &values {
                    if let Some(known) = info.params.iter_mut().find(|p| p.id == *param) {
                        known.value = *value;
                        known.text.clone_from(text);
                    }
                }
            }
            let rows = view.rows.borrow();
            let Some(row) = rows.get(&id) else {
                return;
            };
            let was = view.syncing.replace(true);
            for (param, value, text) in values {
                if let Some((control, label)) = row.plugin.borrow().get(&param) {
                    match control {
                        // The slider being dragged already shows the value.
                        PluginControl::Scale(scale) => {
                            if !scale.has_focus() {
                                scale.set_value(value);
                            }
                        }
                        PluginControl::Switch(switch) => switch.set_active(value > 0.5),
                    }
                    label.set_label(&tidy(&text));
                }
            }
            view.syncing.set(was);
        }
        ChainEvent::State(id, saved) => {
            if let Some(stage) = state.processing.borrow_mut().stage_mut(id) {
                stage.state = Some(saved);
            }
            save_soon(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tidy;

    #[test]
    fn plugin_values_are_shortened() {
        assert_eq!(tidy("10.000000"), "10");
        assert_eq!(tidy("-0.500000 dB"), "-0.5 dB");
        assert_eq!(tidy("-0.001"), "0");
        assert_eq!(tidy("1.25"), "1.25");
        assert_eq!(tidy("1.2.345"), "1.2.345");
        assert_eq!(tidy("Off"), "Off");
        assert_eq!(tidy(""), "");
    }
}
