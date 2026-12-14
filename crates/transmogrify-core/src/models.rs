//! Where speech and voice models live on disk.
//!
//! Models are not bundled: they are downloaded into the user's data folder
//! (`$XDG_DATA_HOME/transmogrify/models`, usually
//! `~/.local/share/transmogrify/models`). Until the app has its own
//! downloader, `scripts/fetch-models.sh` fetches the defaults.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Context as _, Result};

use crate::tts::VoiceModel;

/// Folder name of the default streaming speech recognition model.
pub const DEFAULT_STT_MODEL: &str = "sherpa-onnx-streaming-zipformer-en-2023-06-26";

/// The folder that holds one sub-folder per model. The
/// `TRANSMOGRIFY_MODELS` environment variable overrides it.
pub fn models_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("TRANSMOGRIFY_MODELS").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    data_home.join("transmogrify").join("models")
}

/// True if the folder of `model` exists under `root`.
pub fn voice_installed(root: &Path, model: VoiceModel) -> bool {
    root.join(model.folder()).is_dir()
}

/// True if the speech recognition model exists under `root`.
pub fn stt_installed(root: &Path) -> bool {
    root.join(DEFAULT_STT_MODEL).is_dir()
}

/// A model that can be downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPackage {
    /// Folder the model unpacks to.
    pub folder: &'static str,
    /// Path of the archive under the sherpa-onnx release downloads.
    path: &'static str,
    /// Download size in bytes (for progress before the server answers).
    pub bytes: u64,
}

const DOWNLOAD_BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download";

/// Speech recognition, then the two voice models.
pub const PACKAGES: [ModelPackage; 3] = [
    ModelPackage {
        folder: DEFAULT_STT_MODEL,
        path: "asr-models/sherpa-onnx-streaming-zipformer-en-2023-06-26.tar.bz2",
        bytes: 310_414_022,
    },
    ModelPackage {
        folder: "sherpa-onnx-pocket-tts-int8-2026-01-26",
        path: "tts-models/sherpa-onnx-pocket-tts-int8-2026-01-26.tar.bz2",
        bytes: 98_337_865,
    },
    ModelPackage {
        folder: "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
        path: "tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2",
        bytes: 128_774_318,
    },
];

/// The packages that are not installed under `root` yet.
pub fn missing_packages(root: &Path) -> Vec<ModelPackage> {
    PACKAGES
        .into_iter()
        .filter(|package| !root.join(package.folder).is_dir())
        .collect()
}

/// Counts bytes as they are read and stops when cancelled.
struct Progress<'a, R, F> {
    inner: R,
    done: u64,
    report: F,
    cancel: &'a AtomicBool,
}

impl<R: Read, F: FnMut(u64)> Read for Progress<'_, R, F> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        let read = self.inner.read(buffer)?;
        self.done += read as u64;
        (self.report)(self.done);
        Ok(read)
    }
}

/// Downloads and unpacks one model into `root`. `report` receives the
/// number of bytes downloaded so far. The model folder only appears once
/// it is complete, so an interrupted download leaves nothing half-done.
pub fn download(
    package: &ModelPackage,
    root: &Path,
    report: impl FnMut(u64),
    cancel: &AtomicBool,
) -> Result<()> {
    std::fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
    let url = format!("{DOWNLOAD_BASE}/{}", package.path);
    let response = ureq::get(&url)
        .call()
        .with_context(|| format!("could not download {}", package.folder))?;

    let partial = root.join(format!(".partial-{}", package.folder));
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial)?;
    let result = (|| {
        let reader = Progress {
            inner: response.into_reader(),
            done: 0,
            report,
            cancel,
        };
        let mut archive = tar::Archive::new(bzip2::read::BzDecoder::new(reader));
        // `unpack` refuses entries that would land outside `partial`.
        archive
            .unpack(&partial)
            .context("the download was interrupted or damaged")?;
        let unpacked = partial.join(package.folder);
        if !unpacked.is_dir() {
            bail!("the download did not contain {}", package.folder);
        }
        std::fs::rename(&unpacked, root.join(package.folder)).context("could not install the model")
    })();
    let _ = std::fs::remove_dir_all(&partial);
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    result
}

/// Finds a model file in `dir` whose name starts with `prefix` and ends with
/// `.onnx`. With `prefer_int8`, a quantized `.int8.onnx` file wins when both
/// exist (smaller and faster, slightly less accurate).
pub(crate) fn find_onnx(dir: &Path, prefix: &str, prefer_int8: bool) -> Result<String> {
    let mut plain = None;
    let mut int8 = None;
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(prefix) || !name.ends_with(".onnx") {
            continue;
        }
        if name.ends_with(".int8.onnx") {
            int8 = Some(entry.path());
        } else {
            plain = Some(entry.path());
        }
    }
    let chosen = if prefer_int8 {
        int8.or(plain)
    } else {
        plain.or(int8)
    };
    chosen
        .map(|path| path.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow!("no {prefix}*.onnx file in {}", dir.display()))
}

/// `dir/name` as a string, checked to exist.
pub(crate) fn required(dir: &Path, name: &str) -> Result<String> {
    let path = dir.join(name);
    if !path.exists() {
        return Err(anyhow!("missing model file: {}", path.display()));
    }
    Ok(path.to_string_lossy().into_owned())
}
