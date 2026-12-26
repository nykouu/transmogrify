//! Filter profiles: microphone filters saved under a name, so each voice can
//! have its own. The standard profile is the one there always was
//! (`processing.toml`, beside the settings); the others are files in
//! `filters/` beside it, one per profile.
//!
//! A voice preset names its profile ([`crate::presets::Preset::filters`]);
//! one that names none, or one that is gone, uses the standard profile.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::chain::ChainConfig;

/// The standard profile's id.
pub const STANDARD: &str = "";

/// A profile's name and id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// File name without `.toml`; empty for the standard profile.
    pub id: String,
    /// Empty for the standard profile, which the app names in its language.
    pub name: String,
}

/// A profile file: its name, and the filters as `processing.toml` has them.
#[derive(Debug, Serialize, Deserialize)]
struct ProfileFile {
    name: String,
    #[serde(flatten)]
    chain: ChainConfig,
}

/// The profiles, kept in `dir` (see [`Profiles::new`]).
#[derive(Debug, Clone)]
pub struct Profiles {
    dir: PathBuf,
}

impl Default for Profiles {
    fn default() -> Self {
        Self::new()
    }
}

impl Profiles {
    /// The profiles beside the settings.
    pub fn new() -> Self {
        Self::in_dir(crate::settings::Settings::path().with_file_name("filters"))
    }

    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.toml"))
    }

    /// The standard profile, then the others by name.
    pub fn list(&self) -> Vec<Profile> {
        let mut found: Vec<Profile> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|item| {
                let path = item.path();
                if path.extension().is_none_or(|e| e != "toml") {
                    return None;
                }
                let id = path.file_stem()?.to_str()?.to_string();
                let file = read(&path).ok()?;
                Some(Profile {
                    id,
                    name: file.name,
                })
            })
            .collect();
        found.sort_by_key(|p| p.name.to_lowercase());
        std::iter::once(Profile {
            id: STANDARD.into(),
            name: String::new(),
        })
        .chain(found)
        .collect()
    }

    /// Whether `id` is a profile that is there.
    pub fn exists(&self, id: &str) -> bool {
        id == STANDARD || (valid_id(id) && self.path(id).is_file())
    }

    /// The filters of a profile. One that is gone is the standard profile.
    pub fn load(&self, id: &str, earlier: Option<crate::denoise::NoiseSuppression>) -> ChainConfig {
        if id != STANDARD && valid_id(id) {
            match read(&self.path(id)) {
                Ok(file) => return file.chain,
                Err(err) => log::warn!("filter profile {id}: {err:#}; using the standard one"),
            }
        }
        ChainConfig::load(earlier)
    }

    /// Saves the filters of a profile, keeping its name.
    pub fn save(&self, id: &str, chain: &ChainConfig) {
        if id == STANDARD {
            chain.save();
            return;
        }
        let Some(name) = self.name(id) else {
            log::warn!("filter profile {id} is gone; not saving it");
            return;
        };
        if let Err(err) = self.write(id, &name, chain) {
            log::warn!("could not save filter profile {id}: {err:#}");
        }
    }

    /// A profile's own name; None for the standard one or one that is gone.
    pub fn name(&self, id: &str) -> Option<String> {
        if id == STANDARD || !valid_id(id) {
            return None;
        }
        read(&self.path(id)).ok().map(|file| file.name)
    }

    /// Makes a profile with these filters; returns its id.
    pub fn create(&self, name: &str, chain: &ChainConfig) -> Result<String> {
        let name = clean_name(name)?;
        let base = slug(&name);
        let id = (1..)
            .map(|n| {
                if n == 1 {
                    base.clone()
                } else {
                    format!("{base}-{n}")
                }
            })
            .find(|id| !self.path(id).exists())
            .expect("a free name");
        self.write(&id, &name, chain)?;
        Ok(id)
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        if id == STANDARD || !valid_id(id) {
            bail!("the standard profile keeps its name");
        }
        let name = clean_name(name)?;
        let file = read(&self.path(id))?;
        self.write(id, &name, &file.chain)
    }

    /// Removes a profile. Voices that used it use the standard one.
    pub fn delete(&self, id: &str) -> Result<()> {
        if id == STANDARD || !valid_id(id) {
            bail!("the standard profile cannot be removed");
        }
        std::fs::remove_file(self.path(id)).context("could not remove the profile")
    }

    fn write(&self, id: &str, name: &str, chain: &ChainConfig) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let file = ProfileFile {
            name: name.to_string(),
            chain: chain.clone(),
        };
        let text = toml::to_string_pretty(&file).context("cannot encode the profile")?;
        let path = self.path(id);
        let partial = path.with_extension("partial");
        std::fs::write(&partial, text)?;
        std::fs::rename(&partial, &path)?;
        Ok(())
    }
}

fn read(path: &Path) -> Result<ProfileFile> {
    let text = std::fs::read_to_string(path)?;
    Ok(toml::from_str(&text)?)
}

fn clean_name(name: &str) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        bail!("a profile needs a name");
    }
    Ok(name.chars().take(60).collect())
}

/// Ids are made here, from letters and digits; anything else is not one.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn slug(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        "profile".into()
    } else {
        slug.chars().take(40).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::Recipe;

    #[test]
    fn profiles_are_made_renamed_and_removed() {
        let dir =
            std::env::temp_dir().join(format!("transmogrify-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::in_dir(&dir);
        assert_eq!(profiles.list().len(), 1);

        let broadcast = Recipe::Broadcast.build();
        let id = profiles.create(" Streaming   mic ", &broadcast).unwrap();
        assert_eq!(id, "streaming-mic");
        assert_eq!(profiles.load(&id, None), broadcast);
        let again = profiles.create("Streaming mic", &broadcast).unwrap();
        assert_eq!(again, "streaming-mic-2");

        profiles.rename(&again, "Night").unwrap();
        let names: Vec<String> = profiles.list().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["", "Night", "Streaming mic"]);

        let mut changed = broadcast.clone();
        changed.stages.pop();
        profiles.save(&id, &changed);
        assert_eq!(profiles.load(&id, None), changed);
        assert_eq!(profiles.name(&id).as_deref(), Some("Streaming mic"));

        profiles.delete(&id).unwrap();
        assert!(!profiles.exists(&id));
        // A path is never a profile.
        assert!(!profiles.exists("../settings"));
        assert!(profiles.create("  ", &broadcast).is_err());
        assert!(profiles.delete(STANDARD).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
