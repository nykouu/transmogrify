//! Voice presets: a name, an optional picture and a voice.
//!
//! Each preset is a folder in `$XDG_DATA_HOME/transmogrify/presets`:
//!
//! ```text
//! presets/
//!   gremlin/
//!     preset.toml      name, voice, speed
//!     reference.wav    the voice sample (cloned voices only)
//!     icon.png         optional picture
//!     voice.pth        the RVC voice (RVC voices only)
//!     voice.index      its examples, optional
//!     voicebank/       the UTAU voicebank (UTAU voices only)
//! ```
//!
//! Folders are self-contained so a preset can be shared by copying it.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::live::LiveVoice;
use crate::models::{models_dir, voice_installed};
use crate::pipeline::VoiceSelection;
use crate::rvc::{self, Manner};
use crate::tts::{ReferenceClip, VoiceModel, VoiceParams};
use crate::wav;

const PRESET_FILE: &str = "preset.toml";
const SAMPLE_FILE: &str = "reference.wav";
const RVC_FILE: &str = "voice.pth";
const RVC_INDEX_FILE: &str = "voice.index";
const VOICEBANK_DIR: &str = "voicebank";
const ACTIVE_FILE: &str = "active";
const MANIFEST_FILE: &str = "manifest.toml";

/// File extension of an exported voice.
pub const EXPORT_EXTENSION: &str = "voicepreset";
/// Version of the export format this build reads and writes.
const EXPORT_FORMAT: u32 = 1;
/// Size limits for files inside an imported voice.
const MAX_TEXT_BYTES: u64 = 64 * 1024;
const MAX_ICON_BYTES: u64 = 5 * 1024 * 1024;
const MAX_SAMPLE_BYTES: u64 = 50 * 1024 * 1024;

/// Describes an exported voice, so an importer can tell what it needs.
#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    app_version: String,
    /// Voice model the preset needs (`zipvoice`, `supertonic`, `rvc` or
    /// `utau`).
    model: String,
}

/// What speaks for a cloned voice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CloneEngine {
    /// The graphics card if Qwen3-TTS is installed, otherwise the processor.
    #[default]
    Automatic,
    /// ZipVoice.
    Processor,
    /// Qwen3-TTS.
    Graphics,
}

impl CloneEngine {
    fn is_automatic(&self) -> bool {
        *self == Self::Automatic
    }

    /// The model to use with what is installed under `models_root`.
    pub fn model(self, models_root: &Path) -> VoiceModel {
        if self != Self::Processor && voice_installed(models_root, VoiceModel::Qwen) {
            VoiceModel::Qwen
        } else {
            VoiceModel::Zip
        }
    }
}

/// Where a preset's voice comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PresetVoice {
    /// Imitates the recording stored beside the preset (ZipVoice).
    Cloned,
    /// One of Supertonic's built-in speakers.
    Builtin { speaker: i32 },
    /// The RVC voice stored beside the preset, which changes speech while it
    /// is spoken.
    Rvc {
        /// Semitones higher than the speaker.
        #[serde(default)]
        pitch: f32,
        /// How far the pitch moves, compared to the speaker's.
        #[serde(default = "default_expression")]
        expression: f32,
        /// The rest of how the voice sounds.
        #[serde(default)]
        tuning: RvcTuning,
    },
    /// The UTAU voicebank stored beside the preset, which sings what was
    /// said or typed.
    Utau {
        /// Semitones higher than the voicebank's own voice.
        #[serde(default)]
        pitch: f32,
        /// How far the pitch moves, compared to the speaker's.
        #[serde(default = "default_utau_expression")]
        expression: f32,
    },
    /// A voice of an online service. Its key stays in the keyring and is
    /// never exported.
    Cloud(crate::cloud::CloudVoice),
    /// A classic formant voice (SharpVox or Whackintalk), made on the spot.
    Classic(crate::classic::ClassicVoice),
    /// The user's own voice through the microphone filters, as with no
    /// voice at all: a preset of this kind is a way to switch filters.
    Microphone,
}

/// Voicebanks are recorded on one note, so they gain nothing from more.
pub const DEFAULT_UTAU_EXPRESSION: f32 = 1.0;

fn default_utau_expression() -> f32 {
    DEFAULT_UTAU_EXPRESSION
}

/// Most people speak more evenly than the recordings voices are made from.
pub const DEFAULT_EXPRESSION: f32 = 1.6;

fn default_expression() -> f32 {
    DEFAULT_EXPRESSION
}

/// More of how an RVC voice sounds; see [`Manner`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RvcTuning {
    /// Whether the speaker's usual pitch is moved to `target` (Hz).
    pub automatic: bool,
    pub target: f32,
    /// How much of the voice's index is used (0 to 1).
    pub index: f32,
    /// How much less of it is used for consonants (0 to 1).
    pub protect: f32,
    /// How much the loudness follows the speaker's (0 to 1).
    pub volume: f32,
}

impl Default for RvcTuning {
    fn default() -> Self {
        let manner = Manner::default();
        Self {
            automatic: manner.automatic,
            target: manner.target,
            index: manner.index,
            protect: manner.protect,
            volume: manner.volume,
        }
    }
}

impl RvcTuning {
    /// Keeps every value in its range.
    pub fn clamped(self) -> Self {
        let (low, high) = rvc::TARGET_RANGE;
        let unit = |value: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        Self {
            automatic: self.automatic,
            target: if self.target.is_finite() {
                self.target.clamp(low, high)
            } else {
                rvc::DEFAULT_TARGET
            },
            index: unit(self.index),
            protect: unit(self.protect),
            volume: unit(self.volume),
        }
    }

    pub fn manner(self, pitch: f32, expression: f32) -> Manner {
        Manner {
            pitch,
            expression,
            automatic: self.automatic,
            target: self.target,
            index: self.index,
            protect: self.protect,
            volume: self.volume,
        }
    }
}

/// What [`PresetVoice::Rvc`] may be set to.
pub const MAX_PITCH: f32 = 24.0;
pub const EXPRESSION_RANGE: (f32, f32) = (0.5, 2.5);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// Folder name; not stored in the file.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    pub voice: PresetVoice,
    #[serde(default = "default_speed")]
    pub speed: f32,
    /// Semitones higher, for voices that have no pitch setting of their own
    /// (cloned, built-in and online ones).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pitch: f32,
    /// For cloned voices.
    #[serde(default, skip_serializing_if = "CloneEngine::is_automatic")]
    pub engine: CloneEngine,
    /// File name of the picture inside the preset folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Background music of this voice. It is not exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<crate::sounds::Music>,
    /// The filter profile this voice uses ([`crate::filter_profiles`]);
    /// None is the standard one. It is not exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<String>,
    /// Puts what is said into another language before speaking it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate: Option<crate::translate::Translation>,
}

fn default_speed() -> f32 {
    1.0
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

impl Preset {
    /// Whether [`Preset::pitch`] applies: the voice has no pitch of its own.
    pub fn has_pitch_setting(&self) -> bool {
        matches!(
            self.voice,
            PresetVoice::Cloned | PresetVoice::Builtin { .. } | PresetVoice::Cloud(_)
        )
    }

    /// The model the voice needs, as exported voices state it: the one for
    /// the processor if there is a choice.
    fn model_id(&self) -> &'static str {
        match self.voice {
            PresetVoice::Cloned => VoiceModel::Zip.id(),
            PresetVoice::Builtin { .. } => VoiceModel::Supertonic.id(),
            PresetVoice::Rvc { .. } => "rvc",
            PresetVoice::Utau { .. } => VoiceModel::Utau.id(),
            PresetVoice::Cloud(_) => VoiceModel::Cloud.id(),
            PresetVoice::Classic(_) => VoiceModel::Classic.id(),
            PresetVoice::Microphone => "microphone",
        }
    }

    /// Whether the voice changes speech while it is spoken, and has no use
    /// for text.
    pub fn is_live(&self) -> bool {
        match &self.voice {
            PresetVoice::Rvc { .. } => true,
            PresetVoice::Classic(voice) => voice.is_live(),
            _ => false,
        }
    }
}

/// Which voice is in use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ActiveVoice {
    /// The real voice with the microphone filters, and nothing else: no
    /// speech recognition and no voice model is loaded.
    #[default]
    None,
    /// The voice that comes with the app.
    Default,
    /// A preset, by id.
    Preset(String),
}

impl ActiveVoice {
    /// No folder name can contain a slash.
    const DEFAULT_KEY: &'static str = "/default";

    pub fn key(&self) -> &str {
        match self {
            Self::None => "",
            Self::Default => Self::DEFAULT_KEY,
            Self::Preset(id) => id,
        }
    }

    pub fn parse(key: &str) -> Self {
        match key {
            "" => Self::None,
            Self::DEFAULT_KEY => Self::Default,
            id => Self::Preset(id.to_string()),
        }
    }

    pub fn is_none(&self) -> bool {
        *self == Self::None
    }

    pub fn is_preset(&self, id: &str) -> bool {
        matches!(self, Self::Preset(active) if active == id)
    }
}

/// What a new preset's voice is made from.
pub enum NewVoice<'a> {
    /// A recording of the voice to imitate.
    Sample(&'a wav::Audio),
    Builtin {
        speaker: i32,
    },
    /// An RVC voice: a `.pth` file or an archive with one.
    Rvc {
        model: &'a Path,
        index: Option<&'a Path>,
        pitch: f32,
        expression: f32,
    },
    /// A voice of an online service.
    Cloud(crate::cloud::CloudVoice),
    /// A classic formant voice.
    Classic(crate::classic::ClassicVoice),
    /// The user's own voice, with filters of its own.
    Microphone,
    /// A UTAU voicebank: a folder or a `.zip` archive with one.
    Utau {
        bank: &'a Path,
        pitch: f32,
        expression: f32,
    },
}

/// The folder of presets.
#[derive(Debug, Clone)]
pub struct PresetStore {
    dir: PathBuf,
}

impl PresetStore {
    /// The store in the user's data folder (`TRANSMOGRIFY_PRESETS`
    /// overrides the location).
    pub fn open_default() -> Self {
        if let Some(dir) = std::env::var_os("TRANSMOGRIFY_PRESETS").filter(|v| !v.is_empty()) {
            return Self::open(PathBuf::from(dir));
        }
        let models = crate::models::models_dir();
        let base = models.parent().map(Path::to_path_buf).unwrap_or(models);
        Self::open(base.join("presets"))
    }

    pub fn open(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Whether an RVC voice has an index.
    pub fn has_index(&self, id: &str) -> bool {
        self.folder(id).join(RVC_INDEX_FILE).is_file()
    }

    /// Whether a voicebank voice sings with a DiffSinger voicebank.
    pub fn is_diffsinger(&self, id: &str) -> bool {
        crate::diffsinger::is_bank(&self.folder(id).join(VOICEBANK_DIR))
    }

    pub fn folder(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    /// Path of the preset's picture, if it has one.
    pub fn icon_path(&self, preset: &Preset) -> Option<PathBuf> {
        let path = self.folder(&preset.id).join(preset.icon.as_ref()?);
        path.is_file().then_some(path)
    }

    /// All presets, sorted by name. Broken folders are skipped.
    pub fn list(&self) -> Vec<Preset> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut presets: Vec<Preset> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| {
                let id = entry.file_name().to_string_lossy().into_owned();
                match self.load(&id) {
                    Ok(preset) => Some(preset),
                    Err(err) => {
                        log::warn!("skipping preset {id}: {err:#}");
                        None
                    }
                }
            })
            .collect();
        presets.sort_by_key(|preset| preset.name.to_lowercase());
        presets
    }

    pub fn load(&self, id: &str) -> Result<Preset> {
        let path = self.folder(id).join(PRESET_FILE);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut preset: Preset =
            toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        preset.id = id.to_string();
        Ok(preset)
    }

    /// Creates a preset. `icon` is copied into the preset folder.
    pub fn create(
        &self,
        name: &str,
        voice: NewVoice,
        speed: f32,
        icon: Option<&Path>,
    ) -> Result<Preset> {
        let name = name.trim();
        if name.is_empty() {
            bail!("the voice needs a name");
        }
        let id = self.free_id(name);
        let folder = self.folder(&id);
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;

        let result = (|| {
            let voice = match voice {
                NewVoice::Sample(audio) => {
                    if audio.seconds() < 1.0 {
                        bail!("the voice sample is too short");
                    }
                    wav::write(&folder.join(SAMPLE_FILE), &audio.samples, audio.sample_rate)?;
                    PresetVoice::Cloned
                }
                NewVoice::Builtin { speaker } => PresetVoice::Builtin { speaker },
                NewVoice::Rvc {
                    model,
                    index,
                    pitch,
                    expression,
                } => {
                    let (file, beside) = (folder.join(RVC_FILE), folder.join(RVC_INDEX_FILE));
                    rvc::install(model, index, &file, &beside)?;
                    PresetVoice::Rvc {
                        pitch,
                        expression,
                        tuning: RvcTuning::default(),
                    }
                }
                NewVoice::Utau {
                    bank,
                    pitch,
                    expression,
                } => {
                    crate::utau::install(bank, &folder.join(VOICEBANK_DIR))?;
                    PresetVoice::Utau { pitch, expression }
                }
                NewVoice::Cloud(voice) => PresetVoice::Cloud(voice),
                NewVoice::Classic(voice) => PresetVoice::Classic(voice),
                NewVoice::Microphone => PresetVoice::Microphone,
            };
            let icon = match icon {
                Some(source) => Some(copy_icon(source, &folder)?),
                None => None,
            };
            let preset = Preset {
                id: id.clone(),
                name: name.to_string(),
                voice,
                speed,
                pitch: 0.0,
                engine: CloneEngine::Automatic,
                icon,
                music: None,
                filters: None,
                translate: None,
            };
            self.save(&preset)?;
            Ok(preset)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&folder);
        }
        result
    }

    /// Writes the preset's settings (not its sample or picture).
    pub fn save(&self, preset: &Preset) -> Result<()> {
        let path = self.folder(&preset.id).join(PRESET_FILE);
        let text = toml::to_string_pretty(preset).context("cannot encode the preset")?;
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))
    }

    /// Replaces (or with `None`, removes) the preset's picture.
    pub fn set_icon(&self, preset: &mut Preset, icon: Option<&Path>) -> Result<()> {
        let folder = self.folder(&preset.id);
        if let Some(old) = preset.icon.take() {
            let _ = std::fs::remove_file(folder.join(old));
        }
        if let Some(source) = icon {
            preset.icon = Some(copy_icon(source, &folder)?);
        }
        self.save(preset)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        if id.is_empty() || id.contains(['/', '\\']) || id.starts_with('.') {
            bail!("invalid preset id");
        }
        let folder = self.folder(id);
        std::fs::remove_dir_all(&folder)
            .with_context(|| format!("cannot delete {}", folder.display()))
    }

    /// Writes the preset as a single `.voicepreset` file (a zip archive
    /// with its settings, voice sample and picture).
    pub fn export(&self, preset: &Preset, destination: &Path) -> Result<()> {
        let folder = self.folder(&preset.id);
        let file = std::fs::File::create(destination)
            .with_context(|| format!("cannot write {}", destination.display()))?;
        let mut archive = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        let manifest = Manifest {
            format: EXPORT_FORMAT,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            model: preset.model_id().to_string(),
        };
        archive.start_file(MANIFEST_FILE, options)?;
        archive.write_all(toml::to_string_pretty(&manifest)?.as_bytes())?;
        archive.start_file(PRESET_FILE, options)?;
        let shared = Preset {
            music: None,
            filters: None,
            ..preset.clone()
        };
        archive.write_all(toml::to_string_pretty(&shared)?.as_bytes())?;

        let mut extras = Vec::new();
        if preset.voice == PresetVoice::Cloned {
            extras.push(SAMPLE_FILE.to_string());
        }
        extras.extend(preset.icon.clone());
        for name in extras {
            let bytes =
                std::fs::read(folder.join(&name)).with_context(|| format!("cannot read {name}"))?;
            archive.start_file(name, options)?;
            archive.write_all(&bytes)?;
        }
        if matches!(preset.voice, PresetVoice::Utau { .. }) {
            // Recordings hardly get smaller either.
            let options = options
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(true);
            let bank = folder.join(VOICEBANK_DIR);
            for path in files_in(&bank)? {
                let name = path
                    .strip_prefix(&bank)?
                    .components()
                    .fold(VOICEBANK_DIR.to_string(), |name, part| {
                        format!("{name}/{}", part.as_os_str().to_string_lossy())
                    });
                archive.start_file(name, options)?;
                std::io::copy(&mut std::fs::File::open(&path)?, &mut archive)?;
            }
        }
        if preset.is_live() {
            // These hardly get smaller.
            let options = options
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(true);
            for name in [RVC_FILE, RVC_INDEX_FILE] {
                let path = folder.join(name);
                if name == RVC_INDEX_FILE && !path.is_file() {
                    continue;
                }
                let mut file = std::fs::File::open(&path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                archive.start_file(name, options)?;
                std::io::copy(&mut file, &mut archive)?;
            }
        }
        archive.finish()?;
        Ok(())
    }

    /// Reads a `.voicepreset` file without adding it: enough to show what
    /// it is before the user decides.
    pub fn inspect(source: &Path) -> Result<Preset> {
        Ok(read_export(source)?.preset)
    }

    /// Adds the voice in a `.voicepreset` file to the store. The file is
    /// treated as untrusted: only the expected entries are read, each with
    /// a size limit, and nothing is written outside the new preset folder.
    pub fn import(&self, source: &Path) -> Result<Preset> {
        let export = read_export(source)?;
        let mut preset = export.preset;
        preset.id = self.free_id(&preset.name);
        // A second voice with the same name is told apart by a number.
        let taken: Vec<String> = self.list().into_iter().map(|p| p.name).collect();
        if taken.contains(&preset.name) {
            let base = preset.name.clone();
            let mut n = 2;
            while taken.contains(&preset.name) {
                preset.name = format!("{base} ({n})");
                n += 1;
            }
        }

        let folder = self.folder(&preset.id);
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
        let result = (|| {
            if let Some(sample) = &export.sample {
                std::fs::write(folder.join(SAMPLE_FILE), sample)?;
            }
            if let (Some(name), Some(icon)) = (&preset.icon, &export.icon) {
                std::fs::write(folder.join(name), icon)?;
            }
            if preset.is_live() {
                copy_rvc(source, &folder)?;
            }
            if matches!(preset.voice, PresetVoice::Utau { .. }) {
                let prefix = format!("{VOICEBANK_DIR}/");
                crate::utau::install_from(source, &prefix, &folder.join(VOICEBANK_DIR))?;
            }
            self.save(&preset)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&folder);
        }
        result.map(|()| preset)
    }

    /// The voice settings the pipeline needs to speak as this preset.
    pub fn selection(&self, preset: &Preset) -> Result<VoiceSelection> {
        let mut params = VoiceParams {
            speed: preset.speed,
            ..VoiceParams::default()
        };
        if preset.has_pitch_setting() {
            params.pitch = preset.pitch.clamp(-MAX_PITCH, MAX_PITCH);
        }
        params.translate = preset
            .translate
            .clone()
            .filter(|t| t.language().is_some())
            .map(Arc::new);
        match preset.voice {
            PresetVoice::Cloned => {
                let clip = ReferenceClip::read(&self.folder(&preset.id).join(SAMPLE_FILE))?;
                params.reference = Some(Arc::new(clip));
            }
            PresetVoice::Builtin { speaker } => params.speaker = speaker,
            PresetVoice::Rvc { .. } => bail!("this voice cannot read text"),
            PresetVoice::Cloud(ref voice) => params.cloud = Some(Arc::new(voice.clone())),
            PresetVoice::Classic(ref voice) => params.classic = Some(Arc::new(voice.clone())),
            PresetVoice::Microphone => bail!("this voice is your own"),
            PresetVoice::Utau { pitch, expression } => {
                params.voicebank = Some(Arc::new(crate::utau::UtauSettings {
                    folder: self.folder(&preset.id).join(VOICEBANK_DIR),
                    pitch,
                    expression,
                }));
            }
        }
        let model = match preset.voice {
            PresetVoice::Cloned => preset.engine.model(&models_dir()),
            PresetVoice::Utau { .. } => VoiceModel::Utau,
            PresetVoice::Cloud(_) => VoiceModel::Cloud,
            PresetVoice::Classic(_) => VoiceModel::Classic,
            _ => VoiceModel::Supertonic,
        };
        Ok(VoiceSelection { model, params })
    }

    /// The voice to change speech into, if the preset is of that kind.
    pub fn live_voice(&self, preset: &Preset) -> Option<LiveVoice> {
        match &preset.voice {
            PresetVoice::Rvc {
                pitch,
                expression,
                tuning,
            } => {
                let folder = self.folder(&preset.id);
                Some(LiveVoice::Rvc {
                    model: folder.join(RVC_FILE),
                    index: Some(folder.join(RVC_INDEX_FILE)).filter(|index| index.is_file()),
                    manner: tuning.manner(*pitch, *expression),
                })
            }
            PresetVoice::Classic(voice) if voice.is_live() => Some(LiveVoice::Chip {
                chip: voice.voice.clone(),
                pitch: voice.pitch,
            }),
            _ => None,
        }
    }

    /// The voice that was active last time, if it still exists.
    pub fn active(&self) -> ActiveVoice {
        let text = std::fs::read_to_string(self.dir.join(ACTIVE_FILE)).unwrap_or_default();
        match ActiveVoice::parse(text.trim()) {
            ActiveVoice::Preset(id) if self.load(&id).is_err() => ActiveVoice::None,
            voice => voice,
        }
    }

    /// Remembers the active voice.
    pub fn set_active(&self, voice: &ActiveVoice) {
        let path = self.dir.join(ACTIVE_FILE);
        let result =
            std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&path, voice.key()));
        if let Err(err) = result {
            log::warn!("could not remember the active voice: {err}");
        }
    }

    /// A folder name derived from `name` that is not taken yet.
    fn free_id(&self, name: &str) -> String {
        let mut slug: String = name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect();
        while slug.contains("--") {
            slug = slug.replace("--", "-");
        }
        let slug = slug.trim_matches('-');
        let slug = if slug.is_empty() { "voice" } else { slug };
        let mut id = slug.to_string();
        let mut n = 2;
        while self.folder(&id).exists() {
            id = format!("{slug}-{n}");
            n += 1;
        }
        id
    }
}

/// The validated contents of a `.voicepreset` file.
struct Export {
    preset: Preset,
    sample: Option<Vec<u8>>,
    icon: Option<Vec<u8>>,
}

fn read_export(source: &Path) -> Result<Export> {
    let file =
        std::fs::File::open(source).with_context(|| format!("cannot open {}", source.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("this is not a voice file")?;

    let manifest = read_entry(&mut archive, MANIFEST_FILE, MAX_TEXT_BYTES)?
        .ok_or_else(|| anyhow!("this is not a voice file (no manifest)"))?;
    let manifest: Manifest =
        toml::from_str(&String::from_utf8_lossy(&manifest)).context("invalid manifest")?;
    if manifest.format != EXPORT_FORMAT {
        bail!("this voice was made by a newer version of Transmogrify");
    }

    let text = read_entry(&mut archive, PRESET_FILE, MAX_TEXT_BYTES)?
        .ok_or_else(|| anyhow!("the voice file has no settings"))?;
    let mut preset: Preset =
        toml::from_str(&String::from_utf8_lossy(&text)).context("invalid voice settings")?;
    preset.name = preset.name.trim().chars().take(80).collect();
    if preset.name.is_empty() {
        bail!("the voice has no name");
    }
    preset.speed = preset.speed.clamp(0.5, 2.0);
    preset.pitch = if preset.pitch.is_finite() {
        preset.pitch.clamp(-MAX_PITCH, MAX_PITCH)
    } else {
        0.0
    };
    preset.music = None;
    preset.filters = None;

    let sample = match preset.voice {
        PresetVoice::Cloned => {
            let bytes = read_entry(&mut archive, SAMPLE_FILE, MAX_SAMPLE_BYTES)?
                .ok_or_else(|| anyhow!("the voice file has no voice sample"))?;
            wav::parse(&bytes).context("the voice sample is damaged")?;
            Some(bytes)
        }
        PresetVoice::Builtin { .. } | PresetVoice::Microphone => None,
        PresetVoice::Cloud(ref voice) => {
            if voice.voice.trim().is_empty() || voice.voice.len() > 200 {
                bail!("the voice file names no online voice");
            }
            None
        }
        PresetVoice::Classic(ref mut voice) => {
            if !voice
                .engine
                .voices()
                .iter()
                .any(|(id, _)| *id == voice.voice)
            {
                bail!("the voice file names a voice this version does not have");
            }
            voice.pitch = voice.pitch.clamp(-MAX_PITCH, MAX_PITCH);
            voice.live &= voice.engine == crate::classic::Engine::Lpc;
            None
        }
        PresetVoice::Rvc {
            ref mut pitch,
            ref mut expression,
            ref mut tuning,
        } => {
            *tuning = tuning.clamped();
            if archive.by_name(RVC_FILE).is_err() {
                bail!("the voice file has no RVC voice");
            }
            let (low, high) = EXPRESSION_RANGE;
            *pitch = pitch.clamp(-MAX_PITCH, MAX_PITCH);
            *expression = expression.clamp(low, high);
            None
        }
        PresetVoice::Utau {
            ref mut pitch,
            ref mut expression,
        } => {
            let prefix = format!("{VOICEBANK_DIR}/");
            let has_bank = archive.file_names().any(|name| name.starts_with(&prefix));
            if !has_bank {
                bail!("the voice file has no voicebank");
            }
            let (low, high) = EXPRESSION_RANGE;
            *pitch = pitch.clamp(-MAX_PITCH, MAX_PITCH);
            *expression = expression.clamp(low, high);
            None
        }
    };

    // Only a picture with one of the known names is accepted; anything
    // else the settings point at is ignored.
    let icon_name = preset.icon.take().filter(|name| {
        matches!(
            name.as_str(),
            "icon.png" | "icon.jpg" | "icon.jpeg" | "icon.webp" | "icon.svg"
        )
    });
    let mut icon = None;
    if let Some(name) = icon_name {
        if let Some(bytes) = read_entry(&mut archive, &name, MAX_ICON_BYTES)? {
            preset.icon = Some(name);
            icon = Some(bytes);
        }
    }
    Ok(Export {
        preset,
        sample,
        icon,
    })
}

/// Takes the RVC voice out of a `.voicepreset` file.
fn copy_rvc(source: &Path, folder: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(source)?)?;
    for name in [RVC_FILE, RVC_INDEX_FILE] {
        match archive.by_name(name) {
            Ok(mut entry) => rvc::copy(&mut entry, &folder.join(name))?,
            Err(zip::result::ZipError::FileNotFound) if name == RVC_INDEX_FILE => {}
            Err(err) => return Err(err.into()),
        }
    }
    let index = Some(folder.join(RVC_INDEX_FILE)).filter(|index| index.is_file());
    rvc::check(&folder.join(RVC_FILE), index.as_deref())
}

/// Every file in a folder and the folders inside it.
fn files_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for item in std::fs::read_dir(folder)
        .with_context(|| format!("cannot read {}", folder.display()))?
        .flatten()
    {
        let kind = item.file_type()?;
        if kind.is_dir() {
            files.extend(files_in(&item.path())?);
        } else if kind.is_file() {
            files.push(item.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Reads one named entry, refusing anything larger than `limit`.
fn read_entry(
    archive: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>> {
    let entry = match archive.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    // The declared size can lie, so the read itself is capped too.
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("{name} in the voice file is too large");
    }
    Ok(Some(bytes))
}

/// Copies a picture into `folder` as `icon.<ext>` and returns the file name.
fn copy_icon(source: &Path, folder: &Path) -> Result<String> {
    let extension = source
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg"))
        .ok_or_else(|| anyhow!("the picture must be a PNG, JPEG, WebP or SVG file"))?;
    let name = format!("icon.{extension}");
    std::fs::copy(source, folder.join(&name))
        .with_context(|| format!("cannot copy {}", source.display()))?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> PresetStore {
        let dir =
            std::env::temp_dir().join(format!("transmogrify-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        PresetStore::open(dir)
    }

    /// An RVC voice without any weights.
    fn rvc_file(path: &Path) {
        let mut text = b"\x80\x02}(X\x06\x00\x00\x00weight}X\x06\x00\x00\x00config](".to_vec();
        text.extend([b'K', 1].repeat(12));
        text.extend(b"](K\x0cK\x0aK\x02K\x02e");
        text.extend([b'K', 1].repeat(4));
        text.extend(b"M\x80\xbbeX\x07\x00\x00\x00versionX\x02\x00\x00\x00v2u.");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        archive.start_file("voice/data.pkl", options).unwrap();
        archive.write_all(&text).unwrap();
        archive.finish().unwrap();
    }

    #[test]
    fn rvc_voices_are_kept_and_shared() {
        let store = temp_store("rvc");
        std::fs::create_dir_all(&store.dir).unwrap();
        let source = store.dir.join("source.pth");
        let voice = |model| NewVoice::Rvc {
            model,
            index: None,
            pitch: 12.0,
            expression: 1.6,
        };
        std::fs::write(&source, "something else").unwrap();
        assert!(store.create("No", voice(&source), 1.0, None).is_err());
        assert!(store.list().is_empty());

        rvc_file(&source);
        let preset = store.create("Robot", voice(&source), 1.0, None).unwrap();
        assert!(preset.is_live() && store.selection(&preset).is_err());
        let live = store.live_voice(&store.load(&preset.id).unwrap()).unwrap();
        let LiveVoice::Rvc {
            model,
            index,
            manner,
        } = live
        else {
            panic!("not an RVC voice");
        };
        assert!(model.is_file() && index.is_none());
        assert_eq!((manner.pitch, manner.expression), (12.0, 1.6));

        // Shared in one file, and taken out of the archive it came in.
        let file = store.dir.join("robot.voicepreset");
        store.export(&preset, &file).unwrap();
        assert!(PresetStore::inspect(&file).unwrap().is_live());
        let copy = store.import(&file).unwrap();
        let Some(LiveVoice::Rvc { model, .. }) = store.live_voice(&copy) else {
            panic!("not an RVC voice");
        };
        assert!(model.is_file());
        let zip = store.dir.join("download.zip");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        archive.start_file("Robot/robot.pth", options).unwrap();
        archive.write_all(&std::fs::read(&source).unwrap()).unwrap();
        archive.finish().unwrap();
        assert!(store.create("Zipped", voice(&zip), 1.0, None).is_ok());
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn classic_voices_are_kept_and_shared() {
        let store = temp_store("classic");
        let voice = crate::classic::ClassicVoice {
            engine: crate::classic::Engine::Whackintalk,
            voice: "zarvox".into(),
            pitch: -3.0,
            live: false,
        };
        let preset = store
            .create("Zarvox", NewVoice::Classic(voice.clone()), 1.0, None)
            .unwrap();
        let text = std::fs::read_to_string(store.folder(&preset.id).join(PRESET_FILE)).unwrap();
        assert!(
            text.contains("kind = \"classic\"") && text.contains("engine = \"whackintalk\""),
            "{text}"
        );
        let selection = store.selection(&preset).unwrap();
        assert_eq!(selection.model, VoiceModel::Classic);
        assert_eq!(selection.params.classic.as_deref(), Some(&voice));
        let file = store.dir.join("zarvox.voicepreset");
        store.export(&preset, &file).unwrap();
        assert_eq!(store.import(&file).unwrap().voice, preset.voice);
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn live_speech_chips() {
        let store = temp_store("chip");
        let voice = crate::classic::ClassicVoice {
            engine: crate::classic::Engine::Lpc,
            voice: "tms5100".into(),
            pitch: 2.0,
            live: true,
        };
        let preset = store
            .create("Speak", NewVoice::Classic(voice), 1.0, None)
            .unwrap();
        let preset = store.load(&preset.id).unwrap();
        assert!(preset.is_live());
        assert_eq!(
            store.live_voice(&preset),
            Some(LiveVoice::Chip {
                chip: "tms5100".into(),
                pitch: 2.0
            })
        );
        // Only speech chips can be live.
        let other = crate::classic::ClassicVoice {
            engine: crate::classic::Engine::SharpVox,
            voice: "paul".into(),
            pitch: 0.0,
            live: true,
        };
        let preset = store
            .create("Paul", NewVoice::Classic(other), 1.0, None)
            .unwrap();
        assert!(!store.load(&preset.id).unwrap().is_live());
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn online_voices_are_kept_and_shared() {
        let store = temp_store("cloud");
        let voice = crate::cloud::CloudVoice {
            provider: crate::cloud::Provider::Polly,
            voice: "Joanna".into(),
            language: "en-US".into(),
            model: Some("neural".into()),
        };
        let preset = store
            .create("Joanna", NewVoice::Cloud(voice.clone()), 1.1, None)
            .unwrap();
        let text = std::fs::read_to_string(store.folder(&preset.id).join(PRESET_FILE)).unwrap();
        assert!(
            text.contains("kind = \"cloud\"") && text.contains("provider = \"polly\""),
            "{text}"
        );
        assert_eq!(
            store.load(&preset.id).unwrap().voice,
            PresetVoice::Cloud(voice.clone())
        );
        let selection = store.selection(&preset).unwrap();
        assert_eq!(selection.model, VoiceModel::Cloud);
        assert_eq!(selection.params.cloud.as_deref(), Some(&voice));
        assert_eq!(selection.params.speed, 1.1);

        let file = store.dir.join("joanna.voicepreset");
        store.export(&preset, &file).unwrap();
        let imported = store.import(&file).unwrap();
        assert_eq!(imported.voice, preset.voice);
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn utau_voices_are_kept_and_shared() {
        let store = temp_store("utau");
        let source = store.dir.join("source");
        crate::utau::bank::tests::bank(&source);
        let voice = NewVoice::Utau {
            bank: &source,
            pitch: 3.0,
            expression: 1.0,
        };
        let preset = store.create("Teto", voice, 1.0, None).unwrap();
        assert_eq!(preset.model_id(), "utau");
        let selection = store.selection(&preset).unwrap();
        assert_eq!(selection.model, VoiceModel::Utau);
        let settings = selection.params.voicebank.unwrap();
        assert_eq!(settings.pitch, 3.0);
        assert!(settings.folder.join("oto.ini").is_file());
        assert!(store.live_voice(&preset).is_none());

        let file = store.dir.join("teto.voicepreset");
        store.export(&preset, &file).unwrap();
        let imported = store.import(&file).unwrap();
        assert_eq!(imported.voice, preset.voice);
        let folder = store.folder(&imported.id).join(VOICEBANK_DIR);
        assert!(folder.join("high/oto.ini").is_file() && folder.join("あ.wav").is_file());
        assert!(crate::utau::bank::Bank::open(&folder).is_ok());

        // A voicebank that is not one is not kept.
        std::fs::create_dir_all(store.dir.join("empty")).unwrap();
        let voice = NewVoice::Utau {
            bank: &store.dir.join("empty"),
            pitch: 0.0,
            expression: 1.0,
        };
        assert!(store.create("Nothing", voice, 1.0, None).is_err());
        assert!(!store.folder("nothing").exists());
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn create_list_select_delete() {
        let store = temp_store("crud");
        assert!(store.list().is_empty());

        let audio = wav::Audio {
            samples: vec![0.1; 16_000 * 2],
            sample_rate: 16_000,
        };
        let cloned = store
            .create("Gremlin!", NewVoice::Sample(&audio), 1.1, None)
            .unwrap();
        assert_eq!(cloned.id, "gremlin");
        let builtin = store
            .create("Announcer", NewVoice::Builtin { speaker: 3 }, 1.0, None)
            .unwrap();
        // Same name again gets its own folder.
        let twin = store
            .create("Gremlin", NewVoice::Builtin { speaker: 1 }, 1.0, None)
            .unwrap();
        assert_eq!(twin.id, "gremlin-2");

        let names: Vec<_> = store.list().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Announcer", "Gremlin", "Gremlin!"]);

        let selection = store.selection(&cloned).unwrap();
        assert_eq!(selection.model, VoiceModel::Zip);
        assert_eq!(
            selection.params.reference.as_ref().unwrap().sample_rate,
            16_000
        );
        assert_eq!(store.selection(&builtin).unwrap().params.speaker, 3);

        assert_eq!(store.active(), ActiveVoice::None);
        store.set_active(&ActiveVoice::Default);
        assert_eq!(store.active(), ActiveVoice::Default);
        store.set_active(&ActiveVoice::Preset(cloned.id.clone()));
        assert!(store.active().is_preset("gremlin"));
        store.delete(&cloned.id).unwrap();
        assert_eq!(store.active(), ActiveVoice::None);
        assert_eq!(store.list().len(), 2);

        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn export_then_import_round_trips() {
        let store = temp_store("export");
        let audio = wav::Audio {
            samples: vec![0.2; 16_000 * 2],
            sample_rate: 16_000,
        };
        let original = store
            .create("Ember", NewVoice::Sample(&audio), 1.2, None)
            .unwrap();
        let file = store.dir.join("ember.voicepreset");
        store.export(&original, &file).unwrap();

        assert_eq!(PresetStore::inspect(&file).unwrap().name, "Ember");
        let copy = store.import(&file).unwrap();
        assert_eq!(copy.name, "Ember (2)");
        assert_eq!(copy.id, "ember-2");
        assert_eq!(copy.speed, 1.2);
        assert!(store.selection(&copy).unwrap().params.reference.is_some());
        assert_eq!(store.list().len(), 2);

        // Not a zip at all.
        let junk = store.dir.join("junk.voicepreset");
        std::fs::write(&junk, b"hello").unwrap();
        assert!(store.import(&junk).is_err());
        assert_eq!(store.list().len(), 2);
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn rejects_bad_input() {
        let store = temp_store("bad");
        assert!(store
            .create("  ", NewVoice::Builtin { speaker: 0 }, 1.0, None)
            .is_err());
        let short = wav::Audio {
            samples: vec![0.0; 100],
            sample_rate: 16_000,
        };
        assert!(store
            .create("Short", NewVoice::Sample(&short), 1.0, None)
            .is_err());
        // A failed create leaves nothing behind.
        assert!(store.list().is_empty());
        assert!(store.delete("../etc").is_err());
        let _ = std::fs::remove_dir_all(&store.dir);
    }
}
