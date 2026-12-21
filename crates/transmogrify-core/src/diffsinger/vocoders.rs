//! Vocoders installed apart from voicebanks. Many DiffSinger voicebanks do
//! not bring their vocoder; they name one, which OpenUtau installs from a
//! `.oudep` package (a zip with `vocoder.yaml`, the model and `oudep.yaml`)
//! into its `Dependencies` folder.
//!
//! When such a voicebank is added, the vocoder is looked for in the app's
//! own vocoders folder and in OpenUtau's, and copied into the voicebank as
//! `dsvocoder`, as if it had come with it. So the voice keeps working, and
//! goes along when it is exported.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use super::{read_config, read_small, Config, VocoderConfig};

/// Where a voicebank keeps its own vocoder.
pub(crate) const OWN: &str = "dsvocoder";
/// What OpenUtau falls back to when the vocoder named is not installed:
/// it fits nearly every voicebank.
const UNIVERSAL: &str = "pc_nsf_hifigan";
/// What older voicebanks name when they name nothing.
const DEFAULT_NAME: &str = "nsf_hifigan";
/// A vocoder is a model of some tens of megabytes; this is far more.
const MAX_BYTES: u64 = 1_000_000_000;
const MAX_FILES: usize = 100;
/// Where to read about them, and get them.
pub const VOCODERS_PAGE: &str = "https://github.com/xunmengshe/OpenUtau/wiki/Vocoders";

/// A voicebank needs a vocoder that is not installed.
#[derive(Debug)]
pub struct MissingVocoder {
    pub name: String,
}

impl std::fmt::Display for MissingVocoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "this voicebank needs the vocoder “{}”, which is installed apart from it",
            self.name
        )
    }
}

impl std::error::Error for MissingVocoder {}

/// The app's own vocoders.
pub fn folder() -> PathBuf {
    crate::models::models_dir().join("diffsinger-vocoders")
}

/// Folders vocoders are installed in: the app's, then OpenUtau's.
pub(crate) fn installed_in() -> Vec<PathBuf> {
    let mut folders = vec![folder()];
    let data = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty());
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"));
    // In the Flatpak, XDG_DATA_HOME is the app's own; OpenUtau's is in home.
    for data in [data.map(PathBuf::from), home].into_iter().flatten() {
        let openutau = data.join("OpenUtau").join("Dependencies");
        if !folders.contains(&openutau) {
            folders.push(openutau);
        }
    }
    folders
}

/// `oudep.yaml`, which names the package.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Package {
    id: String,
}

/// The vocoder in `dir`, if there is one that works with `config`.
fn fitting(dir: &Path, config: &Config) -> Option<VocoderConfig> {
    let vocoder: VocoderConfig =
        serde_yaml_ng::from_str(&read_small(&dir.join("vocoder.yaml")).ok()?).ok()?;
    let fits = vocoder.sample_rate == config.sample_rate
        && vocoder.hop_size == config.hop_size
        && vocoder.mel_base == config.mel_base
        && config
            .num_mel_bins
            .is_none_or(|bins| bins == vocoder.num_mel_bins)
        && super::inside(dir, dir, &vocoder.model).is_ok_and(|model| model.is_file());
    fits.then_some(vocoder)
}

/// The installed vocoder for a voicebank that names `name`: that one if
/// it is there, or else, as in OpenUtau, a universal one that fits.
fn find(roots: &[PathBuf], name: &str, config: &Config) -> Option<PathBuf> {
    let named = roots.iter().map(|root| root.join(name));
    if let Some(dir) = named.into_iter().find(|dir| fitting(dir, config).is_some()) {
        return Some(dir);
    }
    let mut universal: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root).ok())
        .flatten()
        .flatten()
        .map(|item| item.path())
        .filter(|dir| {
            dir.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(UNIVERSAL))
        })
        .filter(|dir| fitting(dir, config).is_some())
        .collect();
    // The newest: their names end in the date.
    universal.sort_by_key(|dir| dir.file_name().map(|n| n.to_os_string()));
    universal.pop()
}

/// Gives the voicebank in `bank` its vocoder, if it does not bring one:
/// copies the one it names, or else a universal one that fits, from the
/// folders in `roots` ([`installed_in`]).
pub(crate) fn bring(bank: &Path, roots: &[PathBuf]) -> Result<()> {
    if bank.join(OWN).join("vocoder.yaml").is_file() {
        return Ok(());
    }
    let config = read_config(bank)?;
    let name = config
        .vocoder
        .as_deref()
        .filter(|name| !name.is_empty() && *name != OWN)
        .unwrap_or(DEFAULT_NAME)
        .to_string();
    if name.contains(['/', '\\']) || name.starts_with('.') {
        bail!("the voicebank names its vocoder strangely");
    }
    let found = find(roots, &name, &config).ok_or(MissingVocoder { name })?;
    log::info!(
        "DiffSinger vocoder for {}: {}",
        bank.display(),
        found.display()
    );
    let mut budget = (MAX_BYTES, MAX_FILES);
    crate::utau::copy_folder(&found, &bank.join(OWN), &mut budget)
        .context("could not copy the vocoder")
}

/// Installs a vocoder from a `.oudep` package (or a `.zip`, or a folder,
/// with `vocoder.yaml` in it) into the app's vocoders, replacing one of the
/// same name. Returns its name.
pub fn add(source: &Path) -> Result<String> {
    add_to(&folder(), source)
}

fn add_to(root: &Path, source: &Path) -> Result<String> {
    std::fs::create_dir_all(root)?;
    let unpacked = root.join(".adding");
    let _ = std::fs::remove_dir_all(&unpacked);
    let result = (|| {
        if source.is_dir() {
            let mut budget = (MAX_BYTES, MAX_FILES);
            crate::utau::copy_folder(source, &unpacked, &mut budget)?;
        } else {
            std::fs::create_dir_all(&unpacked)?;
            crate::utau::unzip(source, "", &unpacked).context("this is not a vocoder package")?;
        }
        // Its files may be in a folder of their own.
        let dir = std::iter::once(unpacked.clone())
            .chain(
                std::fs::read_dir(&unpacked)?
                    .flatten()
                    .map(|item| item.path())
                    .filter(|path| path.is_dir()),
            )
            .find(|dir| dir.join("vocoder.yaml").is_file())
            .context("there is no vocoder in it")?;
        let vocoder: VocoderConfig =
            serde_yaml_ng::from_str(&read_small(&dir.join("vocoder.yaml"))?)
                .context("cannot read the vocoder's settings")?;
        let model = super::inside(&dir, &dir, &vocoder.model)?;
        if !model.is_file() {
            bail!("the vocoder's model is missing");
        }
        if vocoder.num_mel_bins == 0 || vocoder.num_mel_bins > super::render::MAX_MEL_BINS {
            bail!("the vocoder's settings are wrong");
        }
        let package: Package = read_small(&dir.join("oudep.yaml"))
            .ok()
            .and_then(|text| serde_yaml_ng::from_str(&text).ok())
            .unwrap_or_default();
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("vocoder")
            .to_string();
        let name = [package.id, vocoder.name.unwrap_or_default(), stem]
            .into_iter()
            .map(|name| safe_name(&name))
            .find(|name| !name.is_empty())
            .context("the vocoder has no name")?;
        let to = root.join(&name);
        let _ = std::fs::remove_dir_all(&to);
        std::fs::rename(&dir, &to)?;
        Ok(name)
    })();
    let _ = std::fs::remove_dir_all(&unpacked);
    result
}

/// A name that is safe as a folder name.
fn safe_name(name: &str) -> String {
    let name: String = name
        .trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '+'))
        .collect();
    name.trim_start_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const VOCODER: &str = "name: pc_test\nmodel: pc_test.onnx\nsample_rate: 44100\n\
                           hop_size: 512\nnum_mel_bins: 128\nmel_base: e\n";

    fn package(dir: &Path, file: &str, id: &str) -> PathBuf {
        let path = dir.join(file);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, text) in [
            ("oudep.yaml", format!("id: \"{id}\"\nname: \"{id}\"\n")),
            ("vocoder.yaml", VOCODER.to_string()),
            ("pc_test.onnx", "model".to_string()),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn bank(dir: &Path, name: &str, vocoder: &str) -> PathBuf {
        let bank = dir.join(name);
        std::fs::create_dir_all(&bank).unwrap();
        std::fs::write(
            bank.join("dsconfig.yaml"),
            format!(
                "vocoder: {vocoder}\nsample_rate: 44100\nhop_size: 512\nnum_mel_bins: 128\nmel_base: e\n"
            ),
        )
        .unwrap();
        bank
    }

    #[test]
    fn vocoders_are_added_and_brought_to_banks() {
        let dir =
            std::env::temp_dir().join(format!("transmogrify-vocoders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ours = dir.join("models/diffsinger-vocoders");
        let roots = [ours.clone(), dir.join("data/OpenUtau/Dependencies")];

        // Not installed yet.
        let named = bank(&dir, "named", "pc_nsf_hifigan_test_2025.02");
        let err = bring(&named, &roots).unwrap_err();
        let missing = err.downcast_ref::<MissingVocoder>().unwrap();
        assert_eq!(missing.name, "pc_nsf_hifigan_test_2025.02");

        let file = package(&dir, "pc.oudep", "pc_nsf_hifigan_test_2025.02");
        assert_eq!(add_to(&ours, &file).unwrap(), "pc_nsf_hifigan_test_2025.02");
        bring(&named, &roots).unwrap();
        assert!(named.join(OWN).join("pc_test.onnx").is_file());

        // An old name falls back to the universal vocoder that fits.
        let old = bank(&dir, "old", "nsf_hifigan");
        bring(&old, &roots).unwrap();
        assert!(old.join(OWN).join("vocoder.yaml").is_file());

        // One that does not fit is not used.
        let other = bank(&dir, "other", "nsf_hifigan");
        std::fs::write(
            other.join("dsconfig.yaml"),
            "vocoder: nsf_hifigan\nsample_rate: 24000\nhop_size: 256\nmel_base: e\n",
        )
        .unwrap();
        assert!(bring(&other, &roots)
            .unwrap_err()
            .downcast_ref::<MissingVocoder>()
            .is_some());

        // OpenUtau's, found where it keeps them.
        let openutau = dir.join("data/OpenUtau/Dependencies/kouon_test");
        std::fs::create_dir_all(&openutau).unwrap();
        std::fs::write(openutau.join("vocoder.yaml"), VOCODER).unwrap();
        std::fs::write(openutau.join("pc_test.onnx"), "model").unwrap();
        let kouon = bank(&dir, "kouon", "kouon_test");
        bring(&kouon, &roots).unwrap();
        assert!(kouon.join(OWN).is_dir());

        // A name that leaves the folder is refused.
        let sneaky = bank(&dir, "sneaky", "..");
        assert!(bring(&sneaky, &roots).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
