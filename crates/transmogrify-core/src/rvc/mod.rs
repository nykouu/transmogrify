//! RVC voices: they change what someone says while it is said, and keep how
//! it is said. Nothing is turned into words.
//!
//! The networks run on the graphics card through ONNX Runtime, which is
//! downloaded together with the two models that all voices share.

mod engine;
mod graph;
pub mod host;
mod index;
mod torch;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use graph::Shape;
use torch::{Checkpoint, Value};

pub(crate) use engine::ort;
pub use engine::{
    Device, Listener, Manner, Runtime, Stream, Voice, BLEND_MS, DEFAULT_TARGET, FRAME, TARGET_RANGE,
};
pub use index::Index;

/// Files in the models folder.
pub const HUBERT: &str = "hubert-base-rvc.bin";
pub const RMVPE: &str = "rmvpe.pt";
pub const RUNTIME: &str = "libonnxruntime-webgpu.so.1.27.0";

/// Voices have 50 to 60 MB; indexes can have some hundreds.
const MAX_FILE: u64 = 2_000_000_000;

/// Where ONNX Runtime is. `TRANSMOGRIFY_ONNXRUNTIME` names another file.
pub fn library(models_root: &Path) -> PathBuf {
    std::env::var_os("TRANSMOGRIFY_ONNXRUNTIME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| models_root.join(RUNTIME), PathBuf::from)
}

/// True if RVC voices can be used.
pub fn installed(models_root: &Path) -> bool {
    library(models_root).is_file()
        && [HUBERT, RMVPE]
            .iter()
            .all(|name| models_root.join(name).is_file())
}

/// An RVC voice (`.pth`), opened.
pub struct VoiceFile {
    file: Checkpoint,
    shape: &'static Shape,
    pitched: bool,
    weights: Value,
}

impl VoiceFile {
    pub fn open(path: &Path) -> Result<Self> {
        let file = Checkpoint::open(path)?;
        let (shape, pitched, weights) = engine::describe(&file)?;
        Ok(Self {
            file,
            shape,
            pitched,
            weights,
        })
    }

    /// Whether the voice follows the speaker's pitch, so that it can be
    /// changed.
    pub fn is_pitched(&self) -> bool {
        self.pitched
    }
}

/// The `.index` file beside a voice, if it is clear which one it is.
pub fn index_beside(voice: &Path) -> Option<PathBuf> {
    let files = std::fs::read_dir(voice.parent()?).ok()?;
    let mut found = files.flatten().map(|file| file.path()).filter(|path| {
        // Files called “trained” are left over from making the voice.
        path.extension().is_some_and(|ext| ext == "index")
            && !path.to_string_lossy().contains("trained_")
    });
    found.next().filter(|_| found.next().is_none())
}

/// Copies a voice (`.pth`, or the `.zip` it came in) and its index to
/// `to_voice` and `to_index`, and makes sure that they can be used. An index
/// inside the archive counts if `index` is `None`. Returns whether there is
/// one.
pub fn install(
    voice: &Path,
    index: Option<&Path>,
    to_voice: &Path,
    to_index: &Path,
) -> Result<bool> {
    let zipped = voice
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    if zipped {
        let mut archive = zip::ZipArchive::new(File::open(voice)?)?;
        let mut take = |ending: &str, target: &Path| -> Result<bool> {
            let mut best: Option<(bool, u64, usize)> = None;
            for at in 0..archive.len() {
                let entry = archive.by_index(at)?;
                let name = entry.name().to_lowercase();
                if name.ends_with(ending) && !name.starts_with("__macosx") {
                    // Files for further training are far larger.
                    let rank = (name.contains("trained_"), entry.size(), at);
                    best = Some(best.map_or(rank, |best| best.min(rank)));
                }
            }
            let Some((_, _, at)) = best else {
                return Ok(false);
            };
            copy(&mut archive.by_index(at)?, target)?;
            Ok(true)
        };
        if !take(".pth", to_voice)? {
            bail!("there is no .pth file in the archive");
        }
        if index.is_none() {
            take(".index", to_index)?;
        }
    } else {
        copy(&mut File::open(voice)?, to_voice)?;
    }
    if let Some(index) = index {
        copy(&mut File::open(index)?, to_index)?;
    }
    let index = to_index.is_file();
    check(to_voice, index.then_some(to_index))?;
    Ok(index)
}

/// Copies up to [`MAX_FILE`] bytes; more is an error.
pub fn copy(from: &mut impl Read, to: &Path) -> Result<()> {
    let copied = std::io::copy(&mut from.take(MAX_FILE + 1), &mut File::create(to)?)?;
    if copied > MAX_FILE {
        bail!("the voice is too large");
    }
    Ok(())
}

/// Makes sure that `index` belongs to the voice in `path`.
pub fn check(path: &Path, index: Option<&Path>) -> Result<()> {
    let voice = VoiceFile::open(path)?;
    if let Some(index) = index {
        if Index::open(index)?.size() != voice.shape.features() {
            bail!("the index belongs to another kind of voice");
        }
    }
    Ok(())
}
