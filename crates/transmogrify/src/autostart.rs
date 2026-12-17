//! Starting at login, through a desktop entry in the autostart folder.

use std::path::{Path, PathBuf};

use transmogrify_core::APP_ID;

/// Argument that marks a start at login.
pub const BACKGROUND_ARGUMENT: &str = "--background";

/// Whether the app runs in a Flatpak.
pub fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

fn path() -> PathBuf {
    // Inside a Flatpak the usual folder is a private one; the manifest lets
    // the app write to the real one.
    let config = if in_flatpak() {
        std::env::var_os("HOST_XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| gtk::glib::home_dir().join(".config"))
    } else {
        gtk::glib::user_config_dir()
    };
    config.join("autostart").join(format!("{APP_ID}.desktop"))
}

pub fn is_enabled() -> bool {
    path().is_file()
}

/// Turns starting at login on or off.
pub fn set_enabled(enabled: bool) -> std::io::Result<()> {
    let path = path();
    if !enabled {
        return match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        };
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, entry(&command()?))
}

/// The command that starts this app, as a desktop entry wants it.
fn command() -> std::io::Result<String> {
    if in_flatpak() {
        return Ok(format!("flatpak run {APP_ID}"));
    }
    // An AppImage runs from a folder that is gone once it ends.
    let program = match std::env::var_os("APPIMAGE") {
        Some(image) => PathBuf::from(image),
        None => match crate::replaced_program() {
            Some(program) => program,
            None => std::env::current_exe()?,
        },
    };
    Ok(quote(&program.to_string_lossy()))
}

fn entry(command: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Transmogrify\n\
         Exec={command} {BACKGROUND_ARGUMENT}\n\
         Icon={APP_ID}\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Quotes a program path the way desktop entries want it.
fn quote(program: &str) -> String {
    let mut quoted = String::from("\"");
    for c in program.chars() {
        match c {
            // Escaped once for the quotes and once for the entry's syntax.
            '"' | '`' | '$' => quoted.push_str("\\\\"),
            '\\' => quoted.push_str("\\\\\\"),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_paths_are_quoted() {
        let text = entry(&quote("/home/me/My Apps/100%/transmogrify"));
        assert!(text.contains("Exec=\"/home/me/My Apps/100%%/transmogrify\" --background\n"));
        assert_eq!(quote("a$b"), "\"a\\\\$b\"");
    }
}
