//! Quick phrases: lines kept next to the typing box, to speak with one click
//! or key.

use std::rc::Rc;

use adw::prelude::*;
use transmogrify_core::settings::Phrase;

use crate::i18n::tr;
use crate::window::{say, State};

/// Fills the menu of `button`. New phrases come from what was typed in
/// `entry`.
pub fn connect(state: &Rc<State>, button: &gtk::MenuButton, entry: &gtk::Entry) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(320)
        .child(&list)
        .build();
    let empty = gtk::Label::builder()
        .label(tr("Type something you say often, then save it here"))
        .css_classes(["dimmed"])
        .wrap(true)
        .max_width_chars(30)
        .justify(gtk::Justification::Center)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    let save = gtk::Button::builder().label(tr("Save Typed Text")).build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .width_request(300)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    content.append(&scroller);
    content.append(&empty);
    content.append(&save);
    let popover = gtk::Popover::builder().child(&content).build();
    button.set_popover(Some(&popover));

    let fill = {
        let (state, list, popover) = (Rc::downgrade(state), list.clone(), popover.downgrade());
        move || {
            let (Some(state), Some(popover)) = (state.upgrade(), popover.upgrade()) else {
                return;
            };
            list.remove_all();
            let phrases = state.settings.borrow().phrases.clone();
            scroller.set_visible(!phrases.is_empty());
            empty.set_visible(phrases.is_empty());
            for phrase in phrases {
                list.append(&row(&state, &list, &popover, phrase));
            }
        }
    };
    popover.connect_show({
        let (fill, entry, save) = (fill.clone(), entry.clone(), save.clone());
        move |_| {
            fill();
            save.set_sensitive(!entry.text().trim().is_empty());
        }
    });
    save.connect_clicked({
        let (state, entry) = (Rc::downgrade(state), entry.clone());
        move |save| {
            let Some(state) = state.upgrade() else {
                return;
            };
            state.settings.borrow_mut().add_phrase(&entry.text());
            state.settings.borrow().save();
            entry.set_text("");
            save.set_sensitive(false);
            fill();
        }
    });
}

fn row(
    state: &Rc<State>,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
    phrase: Phrase,
) -> adw::ActionRow {
    let remove = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text(tr("Remove"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(&phrase.text)
        .title_lines(2)
        .activatable(true)
        .build();
    row.add_suffix(&remove);
    row.connect_activated({
        let (state, popover) = (Rc::downgrade(state), popover.downgrade());
        let text = phrase.text;
        move |_| {
            if let Some(state) = state.upgrade() {
                say(&state, &text);
            }
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        }
    });
    remove.connect_clicked({
        let (state, list, row) = (Rc::downgrade(state), list.downgrade(), row.downgrade());
        move |_| {
            if let Some(state) = state.upgrade() {
                let mut settings = state.settings.borrow_mut();
                settings.phrases.retain(|p| p.id != phrase.id);
                settings.save();
            }
            if let (Some(list), Some(row)) = (list.upgrade(), row.upgrade()) {
                list.remove(&row);
            }
        }
    });
    row
}
