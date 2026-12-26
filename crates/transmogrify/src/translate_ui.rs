//! The rows that make a voice translate what is said.

use std::rc::Rc;

use adw::prelude::*;
use transmogrify_core::cloud::secrets::Account as _;
use transmogrify_core::models::{models_dir, voice_installed};
use transmogrify_core::presets::{CloneEngine, Preset, PresetVoice};
use transmogrify_core::translate::{Language, Provider, Translation, LANGUAGES};
use transmogrify_core::tts::VoiceModel;

use crate::i18n::tr;
use crate::window::State;

/// What to know about a service before using it.
pub fn notice(provider: Provider) -> String {
    // Translators: {} is the name of a service, such as DeepL.
    let sent = tr("What you say and type is sent to {}, which may charge for it.")
        .replace("{}", provider.name());
    let more = match provider {
        Provider::DeepL => tr("Free keys end in “:fx” and translate 500,000 characters a month."),
        Provider::Google => tr("Use an API key allowed to use the Cloud Translation API."),
        Provider::Azure => tr("Use the key of a Translator resource, and its region unless it is global."),
        Provider::LibreTranslate => tr("Leave the address empty for libretranslate.com, which needs a key, or give the address of your own server, which may need none."),
        Provider::MyMemory => tr("Free with no key, for a few thousand words a day; an email address allows more."),
    };
    format!("{sent} {more}")
}

/// Whether the voice can speak `language`, and if not, what to say.
fn caveat(preset: &Preset, language: &Language) -> Option<String> {
    if language.code == "en" {
        return None;
    }
    match &preset.voice {
        PresetVoice::Cloned => {
            let qwen = voice_installed(&models_dir(), VoiceModel::Qwen)
                && preset.engine != CloneEngine::Processor;
            if qwen && language.qwen.is_some() {
                None
            } else if qwen {
                Some(tr(
                    "Qwen3-TTS cannot speak this language, so it will sound wrong",
                ))
            } else {
                Some(tr(
                    "Only Qwen3-TTS speaks other languages; ZipVoice speaks English",
                ))
            }
        }
        PresetVoice::Cloud(voice) => {
            if voice.provider == transmogrify_core::cloud::Provider::ElevenLabs {
                None
            } else {
                Some(tr(
                    "Choose a voice of the service that speaks this language",
                ))
            }
        }
        _ => Some(tr(
            "This voice speaks English, so the translation will sound wrong",
        )),
    }
}

pub struct TranslateRows {
    pub language: adw::ComboRow,
    pub provider: adw::ComboRow,
    pub account: adw::ActionRow,
    /// The languages by [`adw::ComboRow::selected`], after "Off".
    languages: Vec<&'static Language>,
}

impl TranslateRows {
    pub fn new(state: &Rc<State>, preset: &Preset) -> Self {
        let mut languages: Vec<&'static Language> = LANGUAGES.iter().collect();
        languages.sort_by_cached_key(|l| tr(l.name).to_lowercase());
        let mut names = vec![tr("Off")];
        names.extend(languages.iter().map(|l| tr(l.name)));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let current = preset.translate.as_ref();
        let at = current
            .and_then(|t| languages.iter().position(|l| l.code == t.to))
            .map_or(0, |at| at + 1);
        let language = adw::ComboRow::builder()
            .title(tr("Translate Into"))
            .model(&gtk::StringList::new(&names))
            .enable_search(true)
            .expression(gtk::PropertyExpression::new(
                gtk::StringObject::static_type(),
                None::<&gtk::Expression>,
                "string",
            ))
            .selected(at as u32)
            .build();

        let providers: Vec<&str> = Provider::ALL.iter().map(|p| p.name()).collect();
        let provider = adw::ComboRow::builder()
            .title(tr("Translated By"))
            .model(&gtk::StringList::new(&providers))
            .selected(
                current
                    .and_then(|t| Provider::ALL.iter().position(|p| *p == t.provider))
                    .unwrap_or(Provider::ALL.len() - 1) as u32,
            )
            .build();
        let account = adw::ActionRow::builder()
            .title(tr("Account"))
            .activatable(true)
            .build();
        account.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

        let rows = Self {
            language,
            provider,
            account,
            languages,
        };
        rows.account.connect_activated({
            let (state, provider) = (state.clone(), rows.provider.clone());
            move |_| {
                let chosen = Provider::ALL[provider.selected() as usize % Provider::ALL.len()];
                let again = state.clone();
                crate::online_voice::edit_account(&state, chosen, &notice(chosen), move || {
                    crate::window::reapply_voice(&again);
                });
            }
        });
        let update = {
            let (language, provider, account) = (
                rows.language.clone(),
                rows.provider.clone(),
                rows.account.clone(),
            );
            let languages = rows.languages.clone();
            let preset = preset.clone();
            move || {
                let chosen = (language.selected() as usize)
                    .checked_sub(1)
                    .and_then(|at| languages.get(at));
                provider.set_visible(chosen.is_some());
                account.set_visible(chosen.is_some());
                language.set_subtitle(&match chosen {
                    Some(l) => caveat(&preset, l)
                        .unwrap_or_else(|| tr("What you say is spoken in this language")),
                    None => tr("What you say is spoken as you say it"),
                });
                let service = Provider::ALL[provider.selected() as usize % Provider::ALL.len()];
                account.set_subtitle(&if service.needs_nothing() {
                    // Translators: {} is the name of a service, such as DeepL.
                    tr("Settings for {}, if any").replace("{}", service.name())
                } else {
                    tr("The key for {}").replace("{}", service.name())
                });
            }
        };
        update();
        let update = Rc::new(update);
        rows.language.connect_selected_notify({
            let update = update.clone();
            move |_| update()
        });
        rows.provider.connect_selected_notify(move |_| update());
        rows
    }

    pub fn append_to(&self, list: &gtk::ListBox) {
        list.append(&self.language);
        list.append(&self.provider);
        list.append(&self.account);
    }

    pub fn read(&self) -> Option<Translation> {
        let language = self
            .languages
            .get((self.language.selected() as usize).checked_sub(1)?)?;
        Some(Translation {
            provider: Provider::ALL[self.provider.selected() as usize % Provider::ALL.len()],
            to: language.code.to_string(),
        })
    }
}
