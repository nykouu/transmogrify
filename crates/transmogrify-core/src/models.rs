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

/// Folder of the speech recognition model.
pub const STT_MODEL: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8";
/// Writes every word out, numbers included; see [`crate::numbers`].
pub const VERBATIM_MODEL: &str = "sherpa-onnx-nemo-ctc-en-conformer-small";
/// Detects when someone is speaking.
pub const VAD_MODEL: &str = "silero_vad.onnx";
/// Removes background noise (48 kHz, streaming).
pub const DENOISER_MODEL: &str = "dpdfnet2_48khz_hr.onnx";
/// ZipVoice as earlier versions installed it: compressed weights only.
pub const EARLIER_ZIPVOICE: &str = "sherpa-onnx-zipvoice-distill-int8-zh-en-emilia";
/// Voice Lock: learns whose voice to keep, and keeps it.
pub const VOICE_LOCK_ENROLL: &str = "voxlock_enroll.onnx";
pub const VOICE_LOCK_CHUNK: &str = "voxlock_chunk_int8.onnx";
/// Turns ZipVoice's output into sound.
pub const VOCODER_MODEL: &str = "vocos_24khz.onnx";
/// English pronunciations for ZipVoice.
pub const ENGLISH_LEXICON: &str = "lexicon-en-us.txt";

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

/// True if everything `model` needs exists under `root`.
pub fn voice_installed(root: &Path, model: VoiceModel) -> bool {
    if model == VoiceModel::Qwen {
        return crate::qwen::library().is_some() && missing_qwen_packages(root).is_empty();
    }
    let folder = root.join(model.folder()).is_dir();
    // The compressed ZipVoice of earlier versions still works.
    let earlier = model == VoiceModel::Zip && root.join(EARLIER_ZIPVOICE).is_dir();
    (folder || earlier) && model.extra_files().iter().all(|f| root.join(f).exists())
}

/// True if the speech recognition models exist under `root`.
pub fn stt_installed(root: &Path) -> bool {
    root.join(STT_MODEL).is_dir() && root.join(VAD_MODEL).is_file()
}

/// A model that can be downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPackage {
    /// Folder (or single file) the model is installed as.
    pub name: &'static str,
    /// Path under the sherpa-onnx release downloads (or a complete address):
    /// a `.tar.bz2` archive that unpacks to `name`, or the file itself.
    path: &'static str,
    /// What arrives must have this checksum, if there is one.
    sha256: Option<&'static str>,
    /// Download size in bytes; near enough to show how far along it is.
    pub bytes: u64,
}

const DOWNLOAD_BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download";

/// Everything the app uses: listening first, then the voices.
pub const PACKAGES: [ModelPackage; 11] = [
    ModelPackage {
        name: DENOISER_MODEL,
        path: "speech-enhancement-models/dpdfnet2_48khz_hr.onnx",
        sha256: None,
        bytes: 10_596_848,
    },
    ModelPackage {
        name: VOICE_LOCK_ENROLL,
        path: "https://github.com/arbazsiddiqui/voxlock/releases/download/sherpa-onnx-models/voxlock_enroll.onnx",
        sha256: None,
        bytes: 12_476_014,
    },
    ModelPackage {
        name: VOICE_LOCK_CHUNK,
        path: "https://github.com/arbazsiddiqui/voxlock/releases/download/sherpa-onnx-models/voxlock_chunk_int8.onnx",
        sha256: None,
        bytes: 66_608_910,
    },
    ModelPackage {
        name: VAD_MODEL,
        path: "asr-models/silero_vad.onnx",
        sha256: None,
        bytes: 643_854,
    },
    ModelPackage {
        name: STT_MODEL,
        path: "asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2",
        sha256: None,
        bytes: 482_440_461,
    },
    ModelPackage {
        name: VERBATIM_MODEL,
        path: "asr-models/sherpa-onnx-nemo-ctc-en-conformer-small.tar.bz2",
        sha256: None,
        bytes: 76_482_338,
    },
    ModelPackage {
        name: "sherpa-onnx-zipvoice-distill-zh-en-emilia",
        path: "tts-models/sherpa-onnx-zipvoice-distill-zh-en-emilia.tar.bz2",
        sha256: None,
        bytes: 634_815_977,
    },
    ModelPackage {
        name: VOCODER_MODEL,
        path: "vocoder-models/vocos_24khz.onnx",
        sha256: None,
        bytes: 54_157_409,
    },
    ModelPackage {
        name: ENGLISH_LEXICON,
        path: "tts-models/lexicon-en-us.txt",
        sha256: None,
        bytes: 6_305_773,
    },
    ModelPackage {
        name: "sherpa-onnx-pocket-tts-int8-2026-01-26",
        path: "tts-models/sherpa-onnx-pocket-tts-int8-2026-01-26.tar.bz2",
        sha256: None,
        bytes: 98_337_865,
    },
    ModelPackage {
        name: "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
        path: "tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2",
        sha256: None,
        bytes: 128_774_318,
    },
];

/// Qwen3-TTS, for computers with a graphics card; offered on its own.
const QWEN_PACKAGES: [ModelPackage; 2] = [
    ModelPackage {
        name: crate::qwen::CODEC,
        path: "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/main/qwen-tokenizer-12hz-Q8_0.gguf",
        sha256: None,
        bytes: 291_200_000,
    },
    ModelPackage {
        name: crate::qwen::TALKER,
        path: "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/main/qwen-talker-1.7b-base-Q8_0.gguf",
        sha256: None,
        bytes: 2_100_000_000,
    },
];

/// What all RVC voices need: the same models as RVC itself, and ONNX Runtime
/// for graphics cards (Microsoft's own build, MIT licence).
const RVC_PACKAGES: [ModelPackage; 3] = [
    ModelPackage {
        name: crate::rvc::RUNTIME,
        path: "https://files.pythonhosted.org/packages/7a/4e/782b2457b863e1748866b82d918323e61c2d0108a01906a278e7a86a3a55/onnxruntime_webgpu-1.27.0-cp313-cp313-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        sha256: Some("3eb30b487d2b428d2e5c1ac538177ab6336cce9b204197135dc5a16753b0258e"),
        bytes: 25_163_821,
    },
    ModelPackage {
        name: crate::rvc::RMVPE,
        path: "https://huggingface.co/lj1995/VoiceConversionWebUI/resolve/e6d0c1a17da07c33557852f9dfa2bd44cc75737d/rmvpe.pt",
        sha256: Some("6d62215f4306e3ca278246188607209f09af3dc77ed4232efdd069798c4ec193"),
        bytes: 181_184_272,
    },
    ModelPackage {
        name: crate::rvc::HUBERT,
        path: "https://huggingface.co/lj1995/VoiceConversionWebUI/resolve/e6d0c1a17da07c33557852f9dfa2bd44cc75737d/hubert_base/pytorch_model.bin",
        sha256: Some("cc8c20f4b90a520757260197a3ff2505705a7adbd20ad9eeaa4e1a9b38442ef5"),
        bytes: 189_206_711,
    },
];

/// The parts of RVC that are not installed under `root` yet.
pub fn missing_rvc_packages(root: &Path) -> Vec<ModelPackage> {
    RVC_PACKAGES
        .into_iter()
        .filter(|package| !root.join(package.name).is_file())
        .collect()
}

/// The parts of Qwen3-TTS that are not installed under `root` yet.
pub fn missing_qwen_packages(root: &Path) -> Vec<ModelPackage> {
    QWEN_PACKAGES
        .into_iter()
        .filter(|package| !root.join(package.name).is_file())
        .collect()
}

/// The packages that are not installed under `root` yet.
pub fn missing_packages(root: &Path) -> Vec<ModelPackage> {
    PACKAGES
        .into_iter()
        .filter(|package| !root.join(package.name).exists())
        .collect()
}

/// The packages some microphone filters need, which are small, that are not
/// installed under `root` yet.
pub fn missing_filter_packages(root: &Path) -> Vec<ModelPackage> {
    let wanted = [DENOISER_MODEL, VOICE_LOCK_ENROLL, VOICE_LOCK_CHUNK];
    let mut missing = missing_packages(root);
    missing.retain(|package| wanted.contains(&package.name));
    missing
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
/// number of bytes downloaded so far. The model only appears once
/// it is complete, so an interrupted download leaves nothing half-done.
pub fn download(
    package: &ModelPackage,
    root: &Path,
    report: impl FnMut(u64),
    cancel: &AtomicBool,
) -> Result<()> {
    std::fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
    let url = if package.path.starts_with("https://") {
        package.path.to_string()
    } else {
        format!("{DOWNLOAD_BASE}/{}", package.path)
    };
    let response = ureq::get(&url)
        .call()
        .with_context(|| format!("could not download {}", package.name))?;

    // What the server says is exact, if it says anything.
    let expected = response
        .header("Content-Length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(package.bytes);

    let partial = root.join(format!(".partial-{}", package.name));
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial)?;
    let result = (|| {
        let mut reader = Progress {
            inner: response.into_reader(),
            done: 0,
            report,
            cancel,
        };
        let unpacked = partial.join(package.name);
        if !package.path.ends_with(".tar.bz2") {
            let mut file = std::fs::File::create(&unpacked)?;
            let written =
                std::io::copy(&mut reader, &mut file).context("the download was interrupted")?;
            file.sync_all()?;
            drop(file);
            if written != expected {
                bail!("the download of {} is incomplete", package.name);
            }
            if let Some(expected) = package.sha256 {
                if checksum(&unpacked)? != expected {
                    bail!("the download of {} is damaged", package.name);
                }
            }
            if package.path.ends_with(".whl") {
                take_library(&unpacked)?;
            }
            return std::fs::rename(&unpacked, root.join(package.name))
                .context("could not install the model");
        }
        let mut archive = tar::Archive::new(bzip2::read::BzDecoder::new(reader));
        // `unpack` refuses entries that would land outside `partial`.
        archive
            .unpack(&partial)
            .context("the download was interrupted or damaged")?;
        if !unpacked.is_dir() {
            bail!("the download did not contain {}", package.name);
        }
        std::fs::rename(&unpacked, root.join(package.name)).context("could not install the model")
    })();
    let _ = std::fs::remove_dir_all(&partial);
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    result
}

fn checksum(path: &Path) -> Result<String> {
    use sha2::Digest as _;
    let mut digest = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut digest)?;
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Replaces a Python package (a zip archive) with the ONNX Runtime library
/// inside.
fn take_library(package: &Path) -> Result<()> {
    let library = package.with_extension("part");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(package)?)?;
    let name = archive
        .file_names()
        .find(|name| name.starts_with("onnxruntime/capi/libonnxruntime.so"))
        .ok_or_else(|| anyhow!("the download did not contain ONNX Runtime"))?
        .to_string();
    let mut file = std::fs::File::create(&library)?;
    std::io::copy(&mut archive.by_name(&name)?, &mut file)?;
    file.sync_all()?;
    std::fs::rename(&library, package)?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_is_taken_out_of_its_package() {
        use std::io::Write as _;
        let package = std::env::temp_dir().join(format!("transmogrify-{}.whl", std::process::id()));
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&package).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for name in [
            "onnxruntime/capi/libonnxruntime_providers_shared.so",
            "onnxruntime/capi/libonnxruntime.so.1.27.0",
        ] {
            archive.start_file(name, options).unwrap();
            archive.write_all(name.as_bytes()).unwrap();
        }
        archive.finish().unwrap();
        take_library(&package).unwrap();
        let library = std::fs::read(&package).unwrap();
        assert_eq!(library, b"onnxruntime/capi/libonnxruntime.so.1.27.0");
        std::fs::write(&package, "abc").unwrap();
        assert_eq!(
            checksum(&package).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(take_library(&package).is_err());
        let _ = std::fs::remove_file(package);
    }
}
