//! Online voices: the New Voice page for them, and the dialog that changes
//! a service's key.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gio, glib};
use transmogrify_core::cloud::{
    self, secrets, CloudVoice, Credentials, Field, Provider, VoiceInfo, ACCESS_KEY, ENDPOINT, KEY,
    REGION, SECRET_KEY,
};
use transmogrify_core::pipeline::VoiceSelection;
use transmogrify_core::presets::NewVoice;
use transmogrify_core::tts::{VoiceModel, VoiceParams};

use crate::i18n::tr;
use crate::new_voice::{
    boxed_list, column, create_button, page as nav_page, picture_row, play_preview, preview_button,
    save, Draft,
};
use crate::window::State;

fn field_title(field: &Field) -> String {
    match field.key {
        KEY => tr("API Key"),
        REGION => tr("Region"),
        ACCESS_KEY => tr("Access Key ID"),
        SECRET_KEY => tr("Secret Access Key"),
        ENDPOINT => tr("Relay Address (Optional)"),
        transmogrify_core::translate::EMAIL => tr("Email Address (Optional)"),
        other => other.to_string(),
    }
}

/// What to know about a service before using it.
fn notice(provider: Provider) -> String {
    let sent = if provider == Provider::TikTok {
        tr("What you say and type is sent to the relay and to TikTok.")
    } else {
        // Translators: {} is the name of a service, such as ElevenLabs.
        tr("What you say and type is sent to {}, which may charge for it.")
            .replace("{}", provider.name())
    };
    let more = match provider {
        Provider::TikTok => tr("TikTok has no API of its own: this goes through a free relay run by someone else, which can stop working at any time. No key is needed."),
        Provider::Azure => tr("Use the key and region of a Speech resource, such as eastus."),
        Provider::Polly => tr("Use an access key of an IAM user allowed to use Polly, and a region such as us-east-1."),
        Provider::Google => tr("Use an API key allowed to use the Cloud Text-to-Speech API."),
        Provider::ElevenLabs => tr("Voices from your ElevenLabs library are listed."),
        Provider::Uberduck => tr("Uberduck’s API needs a paid plan."),
    };
    format!("{sent} {more}")
}

/// Rows for a service's key and settings.
#[derive(Clone, Default)]
struct Account {
    rows: Rc<RefCell<Vec<(Field, adw::EntryRow)>>>,
}

impl Account {
    /// Fills `list` with the rows `provider` needs.
    fn show(&self, list: &gtk::ListBox, provider: impl secrets::Account) {
        list.remove_all();
        let rows: Vec<(Field, adw::EntryRow)> = provider
            .fields()
            .iter()
            .map(|field| {
                let row: adw::EntryRow = if field.secret {
                    adw::PasswordEntryRow::new().upcast()
                } else {
                    adw::EntryRow::new()
                };
                row.set_title(&field_title(field));
                if field.key == ENDPOINT && provider.secret_id().starts_with("translate-") {
                    row.set_title(&tr("Server Address (Optional)"));
                }
                list.append(&row);
                (*field, row)
            })
            .collect();
        self.rows.replace(rows);
    }

    fn fill(&self, credentials: &Credentials) {
        for (field, row) in self.rows.borrow().iter() {
            row.set_text(credentials.get(field.key).map_or("", String::as_str));
        }
    }

    fn read(&self) -> Credentials {
        self.rows
            .borrow()
            .iter()
            .map(|(field, row)| (field.key.to_string(), row.text().trim().to_string()))
            .filter(|(_, value)| !value.is_empty())
            .collect()
    }

    fn complete(&self) -> bool {
        self.rows
            .borrow()
            .iter()
            .all(|(field, row)| field.optional || !row.text().trim().is_empty())
    }

    fn connect_changed(&self, changed: impl Fn() + 'static) {
        let changed = Rc::new(changed);
        for (_, row) in self.rows.borrow().iter() {
            let changed = changed.clone();
            row.connect_changed(move |_| changed());
        }
    }
}

/// Fills `account` with what is saved for `provider`, once it is read.
fn load_saved(
    account: &Account,
    provider: impl secrets::Account,
    then: impl FnOnce(bool) + 'static,
) {
    let account = account.clone();
    glib::spawn_future_local(async move {
        let saved = gio::spawn_blocking(move || secrets::load(provider)).await;
        let saved = match saved {
            Ok(Ok(saved)) => saved,
            Ok(Err(err)) => {
                log::warn!("could not read the keyring: {err:#}");
                None
            }
            Err(_) => None,
        };
        if let Some(saved) = &saved {
            account.fill(saved);
        }
        then(saved.is_some());
    });
}

fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["caption", "dimmed"])
        .wrap(true)
        .xalign(0.0)
        .build()
}

fn searchable(row: &adw::ComboRow) {
    row.set_enable_search(true);
    row.set_expression(Some(gtk::PropertyExpression::new(
        gtk::StringObject::static_type(),
        None::<&gtk::Expression>,
        "string",
    )));
}

fn describe(voice: &VoiceInfo) -> String {
    [
        voice.name.as_str(),
        voice.language.as_str(),
        voice.gender.as_str(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// The New Voice page for an online voice.
pub fn page(state: &Rc<State>, dialog: &adw::Dialog, draft: &Rc<Draft>) -> adw::NavigationPage {
    let names: Vec<&str> = Provider::ALL.iter().map(|p| p.name()).collect();
    let service = adw::ComboRow::builder()
        .title(tr("Service"))
        .model(&gtk::StringList::new(&names))
        .build();
    let account = Account::default();
    let account_list = boxed_list(&[]);
    let about = label("");
    let get_key = gtk::LinkButton::builder()
        .label(tr("Get a Key"))
        .halign(gtk::Align::Start)
        .build();
    let find = gtk::Button::builder()
        .label(tr("Find Voices"))
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();

    let voices: Rc<RefCell<Vec<VoiceInfo>>> = Rc::default();
    // The service the voices are from.
    let found_for: Rc<Cell<Option<Provider>>> = Rc::default();
    let voice_row = adw::ComboRow::builder()
        .title(tr("Voice"))
        .sensitive(false)
        .build();
    searchable(&voice_row);
    let model_row = adw::ComboRow::builder()
        .title(tr("Model"))
        .visible(false)
        .build();
    let models: Rc<RefCell<Vec<String>>> = Rc::default();
    let name = adw::EntryRow::builder().title(tr("Name")).build();
    // The name filled in for the last voice, replaced if the user kept it.
    let given_name: Rc<RefCell<String>> = Rc::default();
    let picture = picture_row(state, draft);
    let preview = preview_button();
    let create = create_button();

    let provider = {
        let service = service.clone();
        move || Provider::ALL[service.selected() as usize % Provider::ALL.len()]
    };
    let chosen: Rc<dyn Fn() -> Option<CloudVoice>> = Rc::new({
        let (voices, voice_row, found_for) = (voices.clone(), voice_row.clone(), found_for.clone());
        let (models, model_row) = (models.clone(), model_row.clone());
        move || {
            let provider = found_for.get()?;
            let voices = voices.borrow();
            let info = voices.get(voice_row.selected() as usize)?;
            let mut voice = info.voice(provider);
            if model_row.is_visible() {
                voice.model = models.borrow().get(model_row.selected() as usize).cloned();
            }
            Some(voice)
        }
    });
    let update = Rc::new({
        let (create, preview, name, chosen) = (
            create.clone(),
            preview.clone(),
            name.clone(),
            chosen.clone(),
        );
        move || {
            let ready = chosen().is_some();
            preview.set_sensitive(ready);
            create.set_sensitive(ready && !name.text().trim().is_empty());
        }
    });
    update();
    name.connect_changed({
        let update = update.clone();
        move |_| update()
    });

    // A new service: its rows, what was saved for it, and no voices yet.
    let switch = Rc::new({
        let (account, account_list, about, get_key) = (
            account.clone(),
            account_list.clone(),
            about.clone(),
            get_key.clone(),
        );
        let (voices, voice_row, model_row, found_for, find) = (
            voices.clone(),
            voice_row.clone(),
            model_row.clone(),
            found_for.clone(),
            find.clone(),
        );
        let (update, provider) = (update.clone(), provider.clone());
        move || {
            let provider = provider();
            account.show(&account_list, provider);
            about.set_label(&notice(provider));
            get_key.set_uri(provider.keys_page());
            get_key.set_label(&if provider == Provider::TikTok {
                tr("About the Relay")
            } else {
                tr("Get a Key")
            });
            voices.borrow_mut().clear();
            found_for.set(None);
            voice_row.set_model(None::<&gio::ListModel>);
            voice_row.set_sensitive(false);
            voice_row.set_subtitle(&tr("Find the voices first"));
            model_row.set_visible(false);
            let find = find.clone();
            find.set_sensitive(account.complete());
            account.connect_changed({
                let (account, find) = (account.clone(), find.clone());
                move || find.set_sensitive(account.complete())
            });
            load_saved(&account, provider, {
                let (account, find) = (account.clone(), find.clone());
                move |_| find.set_sensitive(account.complete())
            });
            update();
        }
    });
    service.connect_selected_notify({
        let switch = switch.clone();
        move |_| switch()
    });

    // The models a voice can be made with.
    let show_models = Rc::new({
        let (voices, voice_row, model_row, models, found_for) = (
            voices.clone(),
            voice_row.clone(),
            model_row.clone(),
            models.clone(),
            found_for.clone(),
        );
        move || {
            let Some(provider) = found_for.get() else {
                return;
            };
            let choices: Vec<(String, String)> = match provider {
                Provider::Polly => voices
                    .borrow()
                    .get(voice_row.selected() as usize)
                    .map(|voice| {
                        let best = voice.voice(provider).model;
                        let mut engines = voice.models.clone();
                        // The best one first.
                        engines.sort_by_key(|engine| Some(engine) != best.as_ref());
                        engines.into_iter().map(|e| (e.clone(), e)).collect()
                    })
                    .unwrap_or_default(),
                _ => provider
                    .models()
                    .iter()
                    .map(|(id, name)| (id.to_string(), name.to_string()))
                    .collect(),
            };
            let names: Vec<&str> = choices.iter().map(|(_, name)| name.as_str()).collect();
            model_row.set_model(Some(&gtk::StringList::new(&names)));
            model_row.set_visible(choices.len() > 1);
            models.replace(choices.into_iter().map(|(id, _)| id).collect());
        }
    });
    voice_row.connect_selected_notify({
        let (voices, name, given_name) = (voices.clone(), name.clone(), given_name.clone());
        let (show_models, update) = (show_models.clone(), update.clone());
        move |row| {
            show_models();
            if let Some(voice) = voices.borrow().get(row.selected() as usize) {
                let current = name.text().trim().to_string();
                if current.is_empty() || current == *given_name.borrow() {
                    name.set_text(&voice.name);
                    given_name.replace(voice.name.clone());
                }
            }
            update();
        }
    });
    model_row.connect_selected_notify({
        let update = update.clone();
        move |_| update()
    });

    find.connect_clicked({
        let (state, account, provider) = (state.clone(), account.clone(), provider.clone());
        let (voices, voice_row, found_for) = (voices.clone(), voice_row.clone(), found_for.clone());
        let (show_models, update, name, given_name) = (
            show_models.clone(),
            update.clone(),
            name.clone(),
            given_name.clone(),
        );
        move |button| {
            let provider = provider();
            let credentials = account.read();
            button.set_sensitive(false);
            voice_row.set_subtitle(&tr("Finding voices…"));
            let work = gio::spawn_blocking(move || {
                let found = cloud::voices(provider, &credentials)?;
                // Only a key that works is kept.
                secrets::store(provider, &credentials)?;
                anyhow::Ok(found)
            });
            let (state, button, voices, voice_row, found_for) = (
                state.clone(),
                button.clone(),
                voices.clone(),
                voice_row.clone(),
                found_for.clone(),
            );
            let (show_models, update, name, given_name) = (
                show_models.clone(),
                update.clone(),
                name.clone(),
                given_name.clone(),
            );
            glib::spawn_future_local(async move {
                button.set_sensitive(true);
                let found = match work.await {
                    Ok(Ok(found)) => found,
                    Ok(Err(err)) => {
                        log::warn!("could not list the voices of {}: {err:#}", provider.name());
                        voice_row.set_subtitle(&tr("Find the voices first"));
                        state.toast(
                            &tr("The voices could not be found: {}")
                                .replace("{}", &glib::markup_escape_text(&format!("{err:#}"))),
                        );
                        return;
                    }
                    Err(_) => return,
                };
                let labels: Vec<String> = found.iter().map(describe).collect();
                let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                // Translators: {} is a number of voices.
                voice_row.set_subtitle(&tr("{} voices").replace("{}", &found.len().to_string()));
                voices.replace(found);
                found_for.set(Some(provider));
                voice_row.set_model(Some(&gtk::StringList::new(&labels)));
                voice_row.set_sensitive(true);
                voice_row.set_selected(0);
                show_models();
                if let Some(voice) = voices.borrow().first() {
                    if name.text().trim().is_empty() {
                        name.set_text(&voice.name);
                        given_name.replace(voice.name.clone());
                    }
                }
                update();
            });
        }
    });

    preview.connect_clicked({
        let (state, chosen) = (state.clone(), chosen.clone());
        move |_| {
            if let Some(voice) = chosen() {
                play_preview(&state, selection(voice));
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
                    NewVoice::Cloud(voice),
                );
            }
        }
    });

    let services = boxed_list(&[service.upcast_ref()]);
    let found = boxed_list(&[voice_row.upcast_ref(), model_row.upcast_ref()]);
    let details = boxed_list(&[name.upcast_ref(), picture.upcast_ref()]);
    let account_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    account_box.append(&account_list);
    account_box.append(&about);
    account_box.append(&get_key);
    let column = column(&[
        services.upcast_ref(),
        account_box.upcast_ref(),
        find.upcast_ref(),
        found.upcast_ref(),
        details.upcast_ref(),
        preview.upcast_ref(),
    ]);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&column)
        .build();
    let page = nav_page(&tr("Online Voice"), "online", &scroll, Some(&create));
    // The keyring is only asked when the page is opened.
    let opened = Cell::new(false);
    page.connect_showing(move |_| {
        if !opened.replace(true) {
            switch();
        }
    });
    page
}

fn selection(voice: CloudVoice) -> VoiceSelection {
    VoiceSelection {
        model: VoiceModel::Cloud,
        params: VoiceParams {
            cloud: Some(Arc::new(voice)),
            ..VoiceParams::default()
        },
    }
}

/// A dialog that changes or removes the key of `provider`. `changed` runs
/// after either.
pub fn edit_key(state: &Rc<State>, provider: Provider, changed: impl Fn() + 'static) {
    edit_account(state, provider, &notice(provider), changed);
}

/// Changes the key and settings of an online voice or translation service.
pub fn edit_account(
    state: &Rc<State>,
    provider: impl secrets::Account,
    notice: &str,
    changed: impl Fn() + 'static,
) {
    let dialog = adw::Dialog::builder()
        .title(provider.name())
        .content_width(420)
        .build();
    let account = Account::default();
    let list = boxed_list(&[]);
    account.show(&list, provider);
    let save = gtk::Button::builder()
        .label(tr("Save"))
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let forget = gtk::Button::builder()
        .label(tr("Remove Key"))
        .halign(gtk::Align::Center)
        .css_classes(["pill", "destructive-action"])
        .visible(false)
        .build();
    account.connect_changed({
        let (account, save) = (account.clone(), save.clone());
        move || save.set_sensitive(account.complete())
    });
    load_saved(&account, provider, {
        let forget = forget.clone();
        move |saved| forget.set_visible(saved)
    });
    let get_key = gtk::LinkButton::builder()
        .label(tr("Get a Key"))
        .uri(provider.keys_page())
        .halign(gtk::Align::Start)
        .build();
    let content = column(&[
        list.upcast_ref(),
        label(notice).upcast_ref(),
        get_key.upcast_ref(),
        forget.upcast_ref(),
    ]);
    let header = adw::HeaderBar::new();
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&content));
    dialog.set_child(Some(&toolbar));

    let changed = Rc::new(changed);
    let finish = {
        let (state, dialog, changed) = (state.clone(), dialog.clone(), changed.clone());
        move |work: gio::JoinHandle<anyhow::Result<()>>, done: String| {
            let (state, dialog, changed) = (state.clone(), dialog.clone(), changed.clone());
            glib::spawn_future_local(async move {
                match work.await {
                    Ok(Ok(())) => {
                        state.toast(&done);
                        changed();
                        dialog.close();
                    }
                    Ok(Err(err)) => {
                        log::error!("could not change the key: {err:#}");
                        state.toast(&tr("The keyring could not be changed"));
                    }
                    Err(_) => {}
                }
            });
        }
    };
    save.connect_clicked({
        let (account, finish) = (account.clone(), finish.clone());
        move |_| {
            let credentials = account.read();
            finish(
                gio::spawn_blocking(move || secrets::store(provider, &credentials)),
                tr("Key saved"),
            );
        }
    });
    forget.connect_clicked(move |_| {
        finish(
            gio::spawn_blocking(move || secrets::forget(provider)),
            tr("Key removed"),
        );
    });
    dialog.present(Some(&state.widgets.window));
}
