//! Translations (gettext). Every user-visible string goes through `tr`.

use gettextrs::{bind_textdomain_codeset, bindtextdomain, setlocale, textdomain, LocaleCategory};

pub const GETTEXT_DOMAIN: &str = "transmogrify";

/// Where compiled translations are installed. Overridden at build time by
/// packaging (for example `/app/share/locale` inside the Flatpak).
const LOCALE_DIR: &str = match option_env!("TRANSMOGRIFY_LOCALEDIR") {
    Some(dir) => dir,
    None => "/usr/share/locale",
};

/// Where the translations are: where `TRANSMOGRIFY_LOCALEDIR` says while
/// running (the AppImage), beside the program (`<prefix>/bin` and
/// `<prefix>/share/locale`, wherever it was installed), or else where
/// packaging said when building.
fn locale_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("TRANSMOGRIFY_LOCALEDIR").filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    let beside = std::env::current_exe().ok().and_then(|exe| {
        let exe = exe.canonicalize().unwrap_or(exe);
        let dir = exe.parent()?.parent()?.join("share").join("locale");
        dir.is_dir().then_some(dir)
    });
    // Only if ours are there: /usr/local/share/locale is there anyway.
    let ours = |dir: &std::path::PathBuf| {
        std::fs::read_dir(dir).is_ok_and(|languages| {
            languages.flatten().any(|language| {
                language
                    .path()
                    .join("LC_MESSAGES")
                    .join(format!("{GETTEXT_DOMAIN}.mo"))
                    .is_file()
            })
        })
    };
    beside.filter(ours).unwrap_or_else(|| LOCALE_DIR.into())
}

pub fn init() {
    setlocale(LocaleCategory::LcAll, "");
    if let Err(err) = bindtextdomain(GETTEXT_DOMAIN, locale_dir()) {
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
