//! Qwen3-TTS on the graphics card, through qwentts.cpp.
//!
//! The library is optional and large, so it is loaded while the app runs: a
//! file called `libqwen.so` that `scripts/build-qwen.sh` makes. Its
//! interface is the C header `src/qwen.h` of qwentts.cpp, of which the parts
//! used here are repeated below.
//!
//! Speech arrives in pieces while it is being made, so it can start playing
//! long before a sentence is finished.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock};

use anyhow::{anyhow, bail, Context as _, Result};
use libloading::{Library, Symbol};
use sherpa_onnx::LinearResampler;

use crate::models::required;
use crate::tts::{
    amplify, level, loudness, ReferenceClip, VoiceBackend, VoiceCaps, VoiceParams, TARGET_RMS,
};

/// The voice model and the part that turns its output into sound.
pub const TALKER: &str = "qwen-talker-1.7b-base-Q8_0.gguf";
pub const CODEC: &str = "qwen-tokenizer-12hz-Q8_0.gguf";
const LIBRARY: &str = "libqwen.so";

pub(crate) const RATE: u32 = 24_000;
/// The layout of the structures below, as the library numbers it.
const ABI_VERSION: c_int = 6;
/// Sound held back before a sentence starts, so that a busy graphics card
/// does not cause gaps.
const HEAD_START: usize = RATE as usize / 5;
/// Quieter than this is silence before the first word.
const SILENCE: f32 = 0.01;

#[repr(C)]
struct Audio {
    samples: *mut f32,
    n_samples: c_int,
    sample_rate: c_int,
    channels: c_int,
}

#[repr(C)]
struct InitParams {
    abi_version: c_int,
    talker_path: *const c_char,
    codec_path: *const c_char,
    use_fa: bool,
    clamp_fp16: bool,
    max_batch: c_int,
    codec_chunk_sec: f32,
    device: *const c_char,
}

#[repr(C)]
struct VoiceRef {
    spk_emb: *mut f32,
    spk_dim: c_int,
    codes: *mut i32,
    frames: c_int,
    num_codebooks: c_int,
}

type ChunkCallback = unsafe extern "C" fn(*const f32, c_int, *mut c_void) -> bool;
type LogCallback = unsafe extern "C" fn(c_int, *const c_char, *mut c_void);

#[repr(C)]
struct TtsParams {
    abi_version: c_int,
    text: *const c_char,
    lang: *const c_char,
    instruct: *const c_char,
    speaker: *const c_char,
    ref_audio_24k: *const f32,
    ref_n_samples: c_int,
    ref_text: *const c_char,
    seed: i64,
    max_new_tokens: c_int,
    temperature: f32,
    top_k: c_int,
    top_p: f32,
    repetition_penalty: f32,
    subtalker_temperature: f32,
    subtalker_top_k: c_int,
    subtalker_top_p: f32,
    dump_dir: *const c_char,
    cancel: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    cancel_user_data: *mut c_void,
    on_chunk: Option<ChunkCallback>,
    on_chunk_user_data: *mut c_void,
    ref_spk_emb: *const f32,
    ref_spk_dim: c_int,
    ref_codes: *const i32,
    ref_frames: c_int,
}

/// Room behind a structure the library fills in, in case it knows a longer
/// one; that is only found out afterwards.
#[repr(C)]
struct Padded<T> {
    value: T,
    spare: [u64; 32],
}

impl<T> Padded<T> {
    /// Lets `fill` write the defaults.
    ///
    /// # Safety
    /// `T` must be one of the structures above, for which zeros are valid.
    unsafe fn filled(fill: unsafe extern "C" fn(*mut T)) -> Self {
        let mut padded: Self = std::mem::zeroed();
        fill(&mut padded.value);
        padded
    }
}

/// The functions of the library.
struct Api {
    init_default_params: unsafe extern "C" fn(*mut InitParams),
    init: unsafe extern "C" fn(*const InitParams) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    last_error: unsafe extern "C" fn() -> *const c_char,
    model_type: unsafe extern "C" fn(*const c_void) -> *const c_char,
    extract_voice_ref: unsafe extern "C" fn(*mut c_void, *const f32, c_int, *mut VoiceRef) -> c_int,
    voice_ref_free: unsafe extern "C" fn(*mut VoiceRef),
    tts_default_params: unsafe extern "C" fn(*mut TtsParams),
    synthesize: unsafe extern "C" fn(*mut c_void, *const TtsParams, *mut Audio) -> c_int,
    audio_free: unsafe extern "C" fn(*mut Audio),
}

impl Api {
    /// The library, loaded once. It stays loaded: graphics drivers do not
    /// survive being unloaded.
    fn get() -> Result<&'static Self> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        API.get_or_init(|| Self::load().map_err(|err| format!("{err:#}")))
            .as_ref()
            .map_err(|err| anyhow!("{err}"))
    }

    fn load() -> Result<Self> {
        let path = library().ok_or_else(|| anyhow!("{LIBRARY} is not installed"))?;
        // The packaged library is built for these.
        #[cfg(target_arch = "x86_64")]
        if !(is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("fma")
            && is_x86_feature_detected!("f16c")
            && is_x86_feature_detected!("bmi2"))
        {
            bail!("this processor is too old for Qwen3-TTS");
        }
        // SAFETY: the file is our own build of qwentts.cpp, whose functions
        // have the types above; the version check below guards the layout.
        unsafe {
            let library =
                Library::new(&path).with_context(|| format!("cannot load {}", path.display()))?;
            let library: &'static Library = Box::leak(Box::new(library));
            unsafe fn function<T: Copy>(library: &'static Library, name: &str) -> Result<T> {
                let symbol: Symbol<T> = library
                    .get(name.as_bytes())
                    .with_context(|| format!("{LIBRARY} has no {name}"))?;
                Ok(*symbol)
            }
            let api = Self {
                init_default_params: function(library, "qt_init_default_params")?,
                init: function(library, "qt_init")?,
                free: function(library, "qt_free")?,
                last_error: function(library, "qt_last_error")?,
                model_type: function(library, "qt_model_type")?,
                extract_voice_ref: function(library, "qt_extract_voice_ref")?,
                voice_ref_free: function(library, "qt_voice_ref_free")?,
                tts_default_params: function(library, "qt_tts_default_params")?,
                synthesize: function(library, "qt_synthesize")?,
                audio_free: function(library, "qt_audio_free")?,
            };
            let found = Padded::filled(api.init_default_params).value.abi_version;
            if found != ABI_VERSION {
                bail!(
                    "{} has interface {found}, not {ABI_VERSION}",
                    path.display()
                );
            }
            let log_set: unsafe extern "C" fn(Option<LogCallback>, *mut c_void) =
                function(library, "qt_log_set")?;
            log_set(Some(forward_log), std::ptr::null_mut());
            Ok(api)
        }
    }

    fn error(&self, what: &str) -> anyhow::Error {
        // SAFETY: returns a string that is valid until the next failure.
        let message = unsafe { text_at((self.last_error)()) };
        anyhow!("{what}: {message}")
    }
}

/// # Safety
/// `text` must be null or a valid C string.
unsafe fn text_at(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    CStr::from_ptr(text).to_string_lossy().into_owned()
}

unsafe extern "C" fn forward_log(level: c_int, message: *const c_char, _: *mut c_void) {
    let level = match level {
        3 => log::Level::Error,
        2 => log::Level::Warn,
        // It reports on every sentence.
        _ => log::Level::Debug,
    };
    log::log!(level, "{}", text_at(message));
}

/// Where the library is, if it is installed. `TRANSMOGRIFY_QWEN` names
/// another file.
pub fn library() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TRANSMOGRIFY_QWEN").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path)).filter(|path| path.is_file());
    }
    let models = crate::models::models_dir();
    let own = models.parent().map(|data| data.join("lib"));
    let beside = std::env::current_exe()
        .ok()
        .and_then(|program| Some(program.parent()?.parent()?.to_path_buf()))
        .into_iter()
        .flat_map(|prefix| {
            [
                prefix.join("lib/transmogrify"),
                prefix.join("lib64/transmogrify"),
            ]
        });
    own.into_iter()
        .chain(beside)
        .map(|folder| folder.join(LIBRARY))
        .find(|path| path.is_file())
}

/// Whether the library can be loaded. Does not touch the graphics card.
pub fn check() -> Result<PathBuf> {
    Api::get()?;
    library().ok_or_else(|| anyhow!("{LIBRARY} is not installed"))
}

/// A voice sample as the model wants it.
struct Voice {
    clip: Arc<ReferenceClip>,
    text: CString,
    latents: VoiceRef,
    /// Brings this voice to the loudness of the others; learned from what
    /// it said before.
    gain: f32,
}

/// The model, loaded on the graphics card.
pub struct Qwen {
    api: &'static Api,
    context: *mut c_void,
    /// Voices used lately, most recent last.
    voices: Vec<Voice>,
}

// SAFETY: the library allows calls from any thread, and `Qwen` is the only
// owner of what its pointers refer to.
unsafe impl Send for Qwen {}

impl Qwen {
    pub fn load(models_root: &Path) -> Result<Self> {
        let api = Api::get()?;
        let talker = CString::new(required(models_root, TALKER)?)?;
        let codec = CString::new(required(models_root, CODEC)?)?;
        // SAFETY: the paths outlive the call, and the version was checked.
        unsafe {
            let mut params = Padded::filled(api.init_default_params);
            params.value.talker_path = talker.as_ptr();
            params.value.codec_path = codec.as_ptr();
            let context = (api.init)(&params.value);
            if context.is_null() {
                return Err(api.error("Qwen3-TTS could not start"));
            }
            let qwen = Self {
                api,
                context,
                voices: Vec::new(),
            };
            let kind = text_at((api.model_type)(context));
            if kind != "base" {
                bail!("{TALKER} cannot imitate voices ({kind})");
            }
            Ok(qwen)
        }
    }

    /// Puts the voice of `clip` last in the list.
    fn prepare(&mut self, clip: &Arc<ReferenceClip>) -> Result<()> {
        if let Some(index) = self.voices.iter().position(|v| Arc::ptr_eq(&v.clip, clip)) {
            let voice = self.voices.remove(index);
            self.voices.push(voice);
            return Ok(());
        }
        let text = CString::new(clip.text.clone().unwrap_or_default().replace('\0', ""))?;
        let mut samples = if clip.sample_rate == RATE {
            clip.samples.clone()
        } else {
            LinearResampler::create(clip.sample_rate as i32, RATE as i32)
                .context("could not create a resampler")?
                .resample(&clip.samples, true)
        };
        // Speech comes out about as loud as the sample.
        level(&mut samples, RATE);
        let mut latents = VoiceRef {
            spk_emb: std::ptr::null_mut(),
            spk_dim: 0,
            codes: std::ptr::null_mut(),
            frames: 0,
            num_codebooks: 0,
        };
        // SAFETY: the samples outlive the call; what comes back is freed
        // with the voice.
        let status = unsafe {
            (self.api.extract_voice_ref)(
                self.context,
                samples.as_ptr(),
                samples.len() as c_int,
                &mut latents,
            )
        };
        if status != 0 {
            return Err(self.api.error("the voice sample could not be used"));
        }
        if self.voices.len() >= 8 {
            let mut oldest = self.voices.remove(0);
            // SAFETY: nothing else refers to it.
            unsafe { (self.api.voice_ref_free)(&mut oldest.latents) };
        }
        self.voices.push(Voice {
            clip: clip.clone(),
            text,
            latents,
            gain: 1.0,
        });
        Ok(())
    }
}

impl Drop for Qwen {
    fn drop(&mut self) {
        // SAFETY: both are owned by this and not used afterwards.
        unsafe {
            for voice in &mut self.voices {
                (self.api.voice_ref_free)(&mut voice.latents);
            }
            (self.api.free)(self.context);
        }
    }
}

/// Passes sound on from the library's own thread. Once the receiver is gone,
/// this tells the library to stop.
unsafe extern "C" fn send_chunk(samples: *const f32, count: c_int, sender: *mut c_void) -> bool {
    let sender = &*(sender as *const mpsc::Sender<Vec<f32>>);
    if samples.is_null() || count <= 0 {
        return true;
    }
    let samples = std::slice::from_raw_parts(samples, count as usize);
    sender.send(samples.to_vec()).is_ok()
}

/// The request, for moving to the thread that waits for the library.
struct Request(*mut c_void, Padded<TtsParams>);

// SAFETY: everything it points to stays in place until that thread ends.
unsafe impl Send for Request {}

impl VoiceBackend for Qwen {
    fn sample_rate(&self) -> u32 {
        RATE
    }

    fn capabilities(&self) -> VoiceCaps {
        VoiceCaps {
            cloning: true,
            speakers: 0,
        }
    }

    fn prepare(&mut self, params: &VoiceParams) -> Result<()> {
        match &params.reference {
            Some(clip) => Qwen::prepare(self, clip),
            None => Ok(()),
        }
    }

    fn synthesize(&mut self, text: &str, params: &VoiceParams) -> Result<Vec<f32>> {
        let mut all = Vec::new();
        self.stream(text, params, &mut |samples| {
            all.extend_from_slice(samples);
            true
        })?;
        Ok(all)
    }

    fn stream(
        &mut self,
        text: &str,
        params: &VoiceParams,
        sink: &mut dyn FnMut(&[f32]) -> bool,
    ) -> Result<()> {
        let clip = params
            .reference
            .as_ref()
            .ok_or_else(|| anyhow!("this voice needs a voice sample"))?;
        Qwen::prepare(self, clip)?;
        let api = self.api;
        let voice = self.voices.last_mut().context("no voice")?;
        let line = CString::new(text.replace('\0', ""))?;
        let (sender, chunks) = mpsc::channel::<Vec<f32>>();

        // SAFETY: as for `load`; all pointers are to things that live until
        // the end of this function, after the library is done with them.
        let mut request = unsafe { Padded::filled(api.tts_default_params) };
        let p = &mut request.value;
        p.text = line.as_ptr();
        let lang = CString::new(
            params
                .translate
                .as_ref()
                .and_then(|t| t.language())
                .and_then(|l| l.qwen)
                .unwrap_or("english"),
        )?;
        p.lang = lang.as_ptr();
        // The same voice from phrase to phrase.
        p.seed = 42;
        p.max_new_tokens = frame_limit(text);
        p.ref_spk_emb = voice.latents.spk_emb;
        p.ref_spk_dim = voice.latents.spk_dim;
        if !voice.text.is_empty() {
            p.ref_text = voice.text.as_ptr();
            p.ref_codes = voice.latents.codes;
            p.ref_frames = voice.latents.frames;
        }
        p.on_chunk = Some(send_chunk);
        p.on_chunk_user_data = std::ptr::from_ref(&sender).cast_mut().cast();
        let request = Request(self.context, request);

        let mut start = Start::default();
        let mut spoken = Vec::new();
        let mut wanted = true;
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                // Takes all of it along, not only its fields.
                let request = request;
                let Request(context, params) = &request;
                let mut audio = Audio {
                    samples: std::ptr::null_mut(),
                    n_samples: 0,
                    sample_rate: 0,
                    channels: 0,
                };
                // SAFETY: see above. This waits until the last chunk was
                // sent. The error is read on the thread it belongs to.
                unsafe {
                    let status = (api.synthesize)(*context, &params.value, &mut audio);
                    (api.audio_free)(&mut audio);
                    if status == 0 {
                        Ok(())
                    } else {
                        Err(api.error("Qwen3-TTS could not speak"))
                    }
                }
            });
            // The sender lives on, so the end of the thread is the end.
            let gain = voice.gain;
            let mut pass_on = |samples: &[f32]| {
                if wanted && samples.is_empty() {
                    wanted = sink(samples);
                } else if wanted {
                    spoken.extend_from_slice(samples);
                    let mut samples = samples.to_vec();
                    amplify(&mut samples, gain);
                    wanted = sink(&samples);
                }
                wanted
            };
            let chunks = chunks;
            let mut stopped = false;
            loop {
                match chunks.recv_timeout(std::time::Duration::from_millis(5)) {
                    Ok(chunk) => {
                        let ready = start.push(chunk);
                        if !pass_on(&ready) {
                            stopped = true;
                            break;
                        }
                    }
                    Err(_) if worker.is_finished() => break,
                    Err(_) => {
                        if !pass_on(&[]) {
                            stopped = true;
                            break;
                        }
                    }
                }
            }
            if !stopped {
                while let Ok(chunk) = chunks.try_recv() {
                    let ready = start.push(chunk);
                    pass_on(&ready);
                }
                let rest = start.finish();
                pass_on(&rest);
            }
            // Makes the library stop early if nobody listens any more.
            drop(chunks);
            let result = worker
                .join()
                .unwrap_or_else(|_| Err(anyhow!("Qwen3-TTS crashed")));
            if stopped {
                Ok(())
            } else {
                result
            }
        });
        result?;
        // Long enough to tell how loud this voice is.
        if spoken.len() > RATE as usize {
            let heard = loudness(&spoken, RATE);
            if heard > 1e-3 {
                let fitting = (TARGET_RMS / heard).clamp(0.25, 4.0);
                voice.gain = (voice.gain + fitting) / 2.0;
            }
        }
        Ok(())
    }
}

/// The most frames (12.5 a second) `text` can reasonably take, so that the
/// model cannot ramble on.
fn frame_limit(text: &str) -> c_int {
    let seconds = 4.0 + text.chars().count() as f32 * 0.2;
    (seconds * 12.5) as c_int
}

/// The beginning of a sentence: drops the silence before the first word and
/// holds back enough to play without gaps.
#[derive(Default)]
struct Start {
    held: Vec<f32>,
    heard: bool,
    flowing: bool,
}

impl Start {
    /// Takes new sound and returns what can be played.
    fn push(&mut self, chunk: Vec<f32>) -> Vec<f32> {
        if self.flowing {
            return chunk;
        }
        self.held.extend(chunk);
        // A little before the first word, for its soft beginning.
        let lead = RATE as usize / 50;
        if !self.heard {
            let first = self.held.iter().position(|s| s.abs() > SILENCE);
            self.heard = first.is_some();
            let cut = first.unwrap_or(self.held.len()).saturating_sub(lead);
            self.held.drain(..cut);
        }
        if !self.heard || self.held.len() < HEAD_START {
            return Vec::new();
        }
        self.flowing = true;
        std::mem::take(&mut self.held)
    }

    /// What is left of a very short sentence.
    fn finish(&mut self) -> Vec<f32> {
        if self.heard {
            std::mem::take(&mut self.held)
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// The numbers come from a C compiler reading qwen.h.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn structures_match_the_header() {
        assert_eq!(size_of::<InitParams>(), 48);
        assert_eq!(size_of::<TtsParams>(), 176);
        assert_eq!(size_of::<VoiceRef>(), 32);
        assert_eq!(size_of::<Audio>(), 24);
        assert_eq!(offset_of!(InitParams, device), 40);
        assert_eq!(offset_of!(InitParams, max_batch), 28);
        assert_eq!(offset_of!(TtsParams, ref_text), 56);
        assert_eq!(offset_of!(TtsParams, seed), 64);
        assert_eq!(offset_of!(TtsParams, max_new_tokens), 72);
        assert_eq!(offset_of!(TtsParams, on_chunk), 128);
        assert_eq!(offset_of!(TtsParams, ref_frames), 168);
        assert_eq!(offset_of!(VoiceRef, num_codebooks), 28);
    }

    #[test]
    fn a_sentence_starts_with_its_first_word() {
        let mut start = Start::default();
        assert!(start.push(vec![0.0; 10_000]).is_empty());
        assert!(start.push(vec![0.5; 100]).is_empty());
        let ready = start.push(vec![0.5; HEAD_START]);
        // All of the words, and a fiftieth of a second before them.
        assert_eq!(ready.len(), 480 + 100 + HEAD_START);
        assert_eq!(start.push(vec![0.0; 7]).len(), 7);

        let mut short = Start::default();
        assert!(short.push(vec![0.5; 50]).is_empty());
        assert_eq!(short.finish().len(), 50);
        let mut silent = Start::default();
        silent.push(vec![0.0; 50_000]);
        assert!(silent.finish().is_empty());
    }

    #[test]
    fn long_text_gets_more_time() {
        assert!(frame_limit("Hi") >= 50);
        assert!(frame_limit(&"word ".repeat(40)) > 500);
    }
}
