//! The dialog for adding a filter or plugin to the processing chain.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use transmogrify_core::filters::FilterKind;
use transmogrify_plugins::{cached, scan, Format, PluginRef, ScanProgress};

use crate::i18n::tr;
use crate::processing_view;
use crate::window::State;

enum Update {
    Progress(ScanProgress),
    Finished(Vec<PluginRef>),
}

/// The same plugin in the formats it is installed in, the best first.
struct Offer {
    versions: Vec<PluginRef>,
}

/// Puts the versions of a plugin together. Formats whose plugins can show
/// their own window come first.
fn offers(plugins: Vec<PluginRef>) -> Vec<Offer> {
    let rank = |format| match format {
        Format::Clap => 0,
        Format::Vst3 => 1,
        Format::Vst2 => 2,
        Format::Lv2 => 3,
    };
    let mut offers: Vec<Offer> = Vec::new();
    for plugin in plugins {
        // The list is sorted by name, so versions are neighbours.
        match offers.last_mut() {
            Some(offer)
                if offer.versions[0].name.eq_ignore_ascii_case(&plugin.name)
                    && offer.versions.iter().all(|v| v.format != plugin.format) =>
            {
                offer.versions.push(plugin);
            }
            _ => offers.push(Offer {
                versions: vec![plugin],
            }),
        }
    }
    for offer in &mut offers {
        offer.versions.sort_by_key(|plugin| rank(plugin.format));
    }
    offers
}

pub fn present(state: &Rc<State>) {
    let dialog = adw::Dialog::builder()
        .title(tr("Add a Filter"))
        .content_width(460)
        .content_height(640)
        .build();
    let search = gtk::SearchEntry::builder()
        .placeholder_text(tr("Search filters and plugins"))
        .hexpand(true)
        .build();
    let refresh = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text(tr("Look for New Plugins"))
        .build();

    let built_in = adw::PreferencesGroup::builder()
        .title(tr("Built-In"))
        .build();
    let query = Rc::new(RefCell::new(String::new()));
    let list = || {
        gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build()
    };
    let built_in_list = list();
    for kind in FilterKind::BUILT_IN {
        let row = adw::ActionRow::builder()
            .title(tr(kind.name()))
            .subtitle(tr(kind.summary()))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
        row.connect_activated({
            let (state, dialog) = (state.clone(), dialog.clone());
            move |_| {
                let id = state.processing.borrow_mut().add(kind).id;
                finish(&state, &dialog, id);
            }
        });
        built_in_list.append(&row);
    }
    built_in.add(&built_in_list);

    let plugins = adw::PreferencesGroup::builder()
        .title(tr("Plugins"))
        .build();
    let plugin_list = list();
    let nothing = gtk::Label::builder()
        .label(tr(
            "No plugins found. CLAP, VST, VST3 and LV2 plugins appear here once installed, and Windows ones once set up with yabridge",
        ))
        .wrap(true)
        .css_classes(["dimmed"])
        .build();
    plugin_list.set_placeholder(Some(&nothing));
    plugins.add(&plugin_list);
    for list in [&built_in_list, &plugin_list] {
        let query = query.clone();
        list.set_filter_func(move |row| {
            let query = query.borrow();
            query.is_empty()
                || row.downcast_ref::<adw::ActionRow>().is_some_and(|row| {
                    let text = format!("{} {}", row.title(), row.subtitle().unwrap_or_default());
                    let text = text.to_lowercase();
                    query.split_whitespace().all(|word| text.contains(word))
                })
        });
    }
    plugin_list.set_placeholder(Some(
        &gtk::Label::builder()
            .label(tr("Nothing found"))
            .css_classes(["dimmed"])
            .margin_top(18)
            .margin_bottom(18)
            .build(),
    ));
    search.connect_search_changed({
        let lists = [built_in_list.clone(), plugin_list.clone()];
        let built_in = built_in.clone();
        move |entry| {
            query.replace(entry.text().to_lowercase());
            for list in &lists {
                list.invalidate_filter();
            }
            let mut index = 0;
            let mut any = false;
            while let Some(row) = lists[0].row_at_index(index) {
                any |= row.is_child_visible();
                index += 1;
            }
            built_in.set_visible(any);
        }
    });

    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    column.append(&built_in);
    column.append(&plugins);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&column)
        .build();
    let bar = gtk::Box::builder()
        .spacing(6)
        .margin_start(18)
        .margin_end(18)
        .margin_bottom(6)
        .build();
    bar.append(&search);
    bar.append(&refresh);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.add_top_bar(&bar);
    toolbar.set_content(Some(&scroller));
    dialog.set_child(Some(&toolbar));

    let fill = Rc::new({
        let (state, dialog, list) = (state.clone(), dialog.downgrade(), plugin_list.clone());
        move |found: Vec<PluginRef>| {
            list.remove_all();
            let Some(dialog) = dialog.upgrade() else {
                return;
            };
            for offer in offers(found) {
                list.append(&plugin_row(&state, &dialog, offer));
            }
        }
    });

    let running = Rc::new(Cell::new(false));
    let look = Rc::new({
        let (plugins, refresh, fill) = (plugins.downgrade(), refresh.downgrade(), fill.clone());
        move || {
            if running.replace(true) {
                return;
            }
            let (sender, updates) = mpsc::channel();
            std::thread::spawn(move || {
                let found = scan(|progress| {
                    let _ = sender.send(Update::Progress(progress));
                });
                let _ = sender.send(Update::Finished(found));
            });
            if let Some(refresh) = refresh.upgrade() {
                refresh.set_sensitive(false);
            }
            let (plugins, refresh) = (plugins.clone(), refresh.clone());
            let (fill, running) = (fill.clone(), running.clone());
            glib::timeout_add_local(Duration::from_millis(80), move || {
                let (Some(plugins), Some(refresh)) = (plugins.upgrade(), refresh.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                while let Ok(update) = updates.try_recv() {
                    match update {
                        Update::Progress(progress) => {
                            let text = tr("Looking for plugins… {} of {}")
                                .replacen("{}", &progress.done.to_string(), 1)
                                .replacen("{}", &progress.total.to_string(), 1);
                            plugins.set_description(Some(&text));
                        }
                        Update::Finished(found) => {
                            plugins.set_description(None);
                            refresh.set_sensitive(true);
                            running.set(false);
                            fill(found);
                            return glib::ControlFlow::Break;
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        }
    });
    refresh.connect_clicked({
        let look = look.clone();
        move |_| look()
    });
    let known = cached();
    let first_time = known.is_empty();
    fill(known);
    if first_time {
        look();
    }

    dialog.present(Some(&state.widgets.window));
    search.grab_focus();
}

fn plugin_row(state: &Rc<State>, dialog: &adw::Dialog, offer: Offer) -> adw::ActionRow {
    let best = offer.versions[0].clone();
    let mut about: Vec<String> = Vec::new();
    if !best.vendor.is_empty() {
        about.push(best.vendor.clone());
    }
    let formats: Vec<&str> = offer.versions.iter().map(|v| v.format.label()).collect();
    about.push(formats.join(", "));
    if best.is_bridged() {
        about.push(tr("Windows plugin"));
    }
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&best.name))
        .subtitle(glib::markup_escape_text(&about.join(" • ")))
        .activatable(true)
        .build();

    let add = Rc::new({
        let (state, dialog) = (Rc::downgrade(state), dialog.downgrade());
        move |plugin: &PluginRef| {
            if let (Some(state), Some(dialog)) = (state.upgrade(), dialog.upgrade()) {
                let id = state.processing.borrow_mut().add_plugin(plugin.clone()).id;
                finish(&state, &dialog, id);
            }
        }
    });
    if offer.versions.len() > 1 {
        // The other formats, for those who care.
        let actions = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        for (index, version) in offer.versions.iter().enumerate() {
            let action = gio::SimpleAction::new(&format!("v{index}"), None);
            let (add, version) = (add.clone(), version.clone());
            // Translators: {} is a plugin format, like VST3.
            let label = tr("Add as {}").replace("{}", version.format.label());
            action.connect_activate(move |_, _| add(&version));
            actions.add_action(&action);
            menu.append(Some(&label), Some(&format!("version.v{index}")));
        }
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(tr("Choose a Format"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .menu_model(&menu)
            .build();
        button.insert_action_group("version", Some(&actions));
        row.add_suffix(&button);
    }
    row.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
    row.connect_activated(move |_| add(&best));
    row
}

fn finish(state: &Rc<State>, dialog: &adw::Dialog, id: u32) {
    dialog.close();
    processing_view::changed(state);
    processing_view::rebuild(state);
    processing_view::reveal(state, id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_of_a_plugin_are_put_together() {
        let plugin = |format, name: &str| PluginRef {
            format,
            path: String::new(),
            uid: String::new(),
            name: name.into(),
            vendor: String::new(),
        };
        let offers = offers(vec![
            plugin(Format::Lv2, "Comp"),
            plugin(Format::Vst3, "Comp"),
            plugin(Format::Vst3, "Comp"),
            plugin(Format::Clap, "Gate"),
        ]);
        let formats: Vec<Vec<Format>> = offers
            .iter()
            .map(|o| o.versions.iter().map(|v| v.format).collect())
            .collect();
        // Two different VST3 plugins can share a name; both are offered.
        assert_eq!(
            formats,
            [
                vec![Format::Vst3, Format::Lv2],
                vec![Format::Vst3],
                vec![Format::Clap]
            ]
        );
    }
}
