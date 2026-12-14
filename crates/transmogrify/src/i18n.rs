//! Translations (gettext). Every user-visible string goes through `tr`.

use gettextrs::{bind_textdomain_codeset, bindtextdomain, setlocale, textdomain, LocaleCategory};

pub const GETTEXT_DOMAIN: &str = "transmogrify";

/// Where compiled translations are installed. Overridden at build time by
/// packaging (for example `/app/share/locale` inside the Flatpak).
const LOCALE_DIR: &str = match option_env!("TRANSMOGRIFY_LOCALEDIR") {
    Some(dir) => dir,
    None => "/usr/share/locale",
};

pub fn init() {
    setlocale(LocaleCategory::LcAll, "");
    if let Err(err) = bindtextdomain(GETTEXT_DOMAIN, LOCALE_DIR) {
        log::warn!("could not bind the translation domain: {err}");
    }
    let _ = bind_textdomain_codeset(GETTEXT_DOMAIN, "UTF-8");
    if let Err(err) = textdomain(GETTEXT_DOMAIN) {
        log::warn!("could not select the translation domain: {err}");
    }
}

/// Translates a user-visible string.
pub fn tr(msgid: &str) -> String {
    gettextrs::gettext(msgid)
}
