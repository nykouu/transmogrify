//! Starting at login, through a desktop entry in the autostart folder.

use std::path::PathBuf;

use transmogrify_core::APP_ID;

/// Argument that marks a start at login.
pub const BACKGROUND_ARGUMENT: &str = "--background";

fn path() -> PathBuf {
    gtk::glib::user_config_dir()
        .join("autostart")
        .join(format!("{APP_ID}.desktop"))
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
    let program = std::env::current_exe()?;
    std::fs::write(path, entry(&program.to_string_lossy()))
}

fn entry(program: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Transmogrify\n\
         Exec={} {BACKGROUND_ARGUMENT}\n\
         Icon={APP_ID}\n\
         X-GNOME-Autostart-enabled=true\n",
        quote(program)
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
        let text = entry("/home/me/My Apps/100%/transmogrify");
        assert!(text.contains("Exec=\"/home/me/My Apps/100%%/transmogrify\" --background\n"));
        assert_eq!(quote("a$b"), "\"a\\\\$b\"");
    }
}
