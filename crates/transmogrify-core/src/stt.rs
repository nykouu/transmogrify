//! Speech recognition.
//!
//! The microphone is listened to continuously by a small voice activity
//! detector. Once the speaker pauses, the whole phrase is recognized in one
//! go. That answers a little later than word-by-word recognition but is far
//! more accurate, because the model hears every word with the ones around
//! it, and it returns punctuation, which the voices need to sound natural.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{anyhow, Context as _, Result};
use sherpa_onnx::{
    LinearResampler, OfflineRecognizer, OfflineRecognizerConfig, VadModelConfig,
    VoiceActivityDetector,
};

use crate::hotwords::{SoundsLike, Tokenizer};
use crate::models::{find_onnx, required, STT_MODEL, VAD_MODEL, VERBATIM_MODEL};
use crate::numbers;
use crate::tts::Melody;

/// Sample rate the speech models work at.
pub const STT_RATE: u32 = 16_000;
/// Silence put around a phrase before it is recognized (1 s).
const PADDING: usize = STT_RATE as usize;
/// Samples the detector looks at in one step (32 ms).
const WINDOW: usize = 512;
const WINDOW_SECS: f32 = WINDOW as f32 / STT_RATE as f32;
/// The detector reports the end of speech this much late.
const VAD_LAG_SECS: f32 = 0.1;
/// Audio kept from before speech was detected, so first syllables survive.
const PRE_ROLL: usize = STT_RATE as usize * 2 / 5;
/// Shorter bursts are coughs, clicks and bumps, not words.
const MIN_SPEECH_SECS: f32 = 0.2;
/// Recognition starts after this much silence, ahead of the end of the
/// pause, so its result is ready in time.
const EAGER_SECS: f32 = 0.25;
/// From this length on, a short pause ends the phrase…
const LONG_PHRASE_SECS: f32 = 10.0;
const SHORT_PAUSE_SECS: f32 = 0.3;
/// …and at this length it is cut at its quietest recent spot.
const MAX_PHRASE_SECS: f32 = 15.0;
/// More pause allowed when what was said so far stops halfway ("I'll say
/// words like Roblox or…"): the speaker is looking for the next word.
const UNFINISHED_EXTRA_SECS: f32 = 0.9;
/// Words a sentence never ends on, even where the recognizer, cut short,
/// wrote a full stop after them.
const NEVER_LAST: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "because", "of", "my", "your", "our", "their", "i'm",
    "i'll", "i've", "i'd", "we're", "you're", "they're", "um", "uh",
];
/// Words a sentence does not end on.
const UNFINISHED: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "so", "because", "if", "than", "that", "to", "of", "for",
    "with", "like", "in", "on", "at", "from", "by", "about", "as", "into", "my", "your", "our",
    "their", "his", "her", "its", "this", "these", "those", "is", "are", "was", "were", "am", "be",
    "i", "i'm", "i'll", "i've", "i'd", "we", "we're", "you", "you're", "they", "they're", "he",
    "she", "it's", "can", "could", "would", "should", "will", "um", "uh",
];

/// Quiet microphones are made louder for listening, up to this many times,
/// so that the loudest recent speech peaks here.
const MAX_GAIN: f32 = 16.0;
const SPEECH_PEAK: f32 = 0.3;
/// How fast the loudest recent peak is forgotten, each window (about half
/// in 20 s).
const PEAK_MEMORY: f32 = 0.999;
/// The microphone's noise is not made louder than this (-34 dB), so that
/// it is not taken for speech.
const NOISE_LEVEL: f32 = 0.02;
/// How fast the noise level may rise, each window (about double in 10 s).
const NOISE_RISE: f32 = 1.002;
/// Sound this much louder than the noise (18 dB) is taken for speech even
/// when the detector misses it, as it does short words in noise; the
/// recognizer then decides whether it was.
const LOUD_OVER_NOISE: f32 = 8.0;
/// Audio after an early guess that is this much louder than the quietest
/// moment of the phrase is a word the detector did not notice: the guess is
/// made again.
const STILL_SPEAKING: f32 = 3.0;

/// Default silence after speech that ends a phrase.
pub const DEFAULT_PAUSE_SECS: f32 = 0.6;

/// What was heard.
#[derive(Debug, Clone, PartialEq)]
pub struct Hypothesis {
    /// The phrase so far, during a pause; empty while someone is talking.
    pub text: String,
    /// True when the phrase is complete.
    pub is_final: bool,
    /// How long ago (in audio time) the last word was spoken.
    pub seconds_since_last_word: f32,
    /// How the phrase was said, with its text.
    pub melody: Option<Arc<Melody>>,
}

/// A speech recognition engine that works on a live stream.
pub trait SpeechToText: Send {
    /// Feeds mono audio and returns what changed, oldest first.
    fn accept(&mut self, sample_rate: u32, samples: &[f32]) -> Vec<Hypothesis>;
    /// Forgets the phrase in progress.
    fn reset(&mut self);
    /// Sets the silence after speech that ends a phrase.
    fn set_pause(&mut self, seconds: f32);
}

/// How strongly words to listen for are preferred. More makes ordinary
/// words come out as them, and drops words around them.
const HOTWORDS_SCORE: f32 = 1.5;
/// Guesses beam search keeps open.
const BEAM: i32 = 4;

/// Turns recorded speech into punctuated text (NVIDIA Parakeet TDT).
pub struct Transcriber {
    dir: PathBuf,
    threads: i32,
    /// The fastest decoding, or beam search while there are words to listen
    /// for, which it needs.
    recognizer: RwLock<Arc<OfflineRecognizer>>,
    tokenizer: Tokenizer,
    words: Mutex<Arc<ListenFor>>,
    /// A small second recognizer that writes numbers as words. Only asked
    /// when a phrase has digits in it, or when the main one heard nothing.
    verbatim: Option<OfflineRecognizer>,
}

/// Words to listen for (see [`crate::hotwords`]).
#[derive(Default)]
struct ListenFor {
    words: Vec<String>,
    /// As the recognizer takes them; empty for none.
    hotwords: String,
    sounds_like: Option<SoundsLike>,
}

impl Transcriber {
    pub fn load(models_root: &Path, threads: i32) -> Result<Self> {
        let dir = models_root.join(STT_MODEL);
        let recognizer = load_recognizer(&dir, threads, false)?;
        let tokenizer = Tokenizer::read(&dir.join("tokens.txt"))?;
        let verbatim = load_verbatim(models_root, threads)
            .inspect_err(|err| log::warn!("numbers may be read differently: {err:#}"))
            .ok();
        Ok(Self {
            dir,
            threads,
            recognizer: RwLock::new(Arc::new(recognizer)),
            tokenizer,
            words: Mutex::default(),
            verbatim,
        })
    }

    /// Listens for `words` from now on: names, game terms and other words
    /// it would not know. Takes a few seconds the first time, or when the
    /// last word is taken away, to load the model again.
    pub fn listen_for(&self, words: &[String]) -> Result<()> {
        let words: Vec<String> = words
            .iter()
            .map(|word| word.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|word| !word.is_empty())
            .collect();
        let before = self.listening();
        if before.words == words {
            return Ok(());
        }
        let hotwords = crate::hotwords::hotwords(&self.tokenizer, &words);
        if hotwords.is_empty() != before.hotwords.is_empty() {
            let recognizer = load_recognizer(&self.dir, self.threads, !hotwords.is_empty())?;
            *self.recognizer.write().expect("the recognizer") = Arc::new(recognizer);
        }
        let sounds_like = (!words.is_empty()).then(|| SoundsLike::new(&words));
        *self.words.lock().expect("the words") = Arc::new(ListenFor {
            words,
            hotwords,
            sounds_like,
        });
        Ok(())
    }

    fn listening(&self) -> Arc<ListenFor> {
        self.words.lock().expect("the words").clone()
    }

    fn recognizer(&self) -> Arc<OfflineRecognizer> {
        self.recognizer.read().expect("the recognizer").clone()
    }

    /// `samples` are mono at [`STT_RATE`].
    ///
    /// The model loses words, sometimes all of them, when speech starts or
    /// ends right at the edge, so the phrase is surrounded with silence.
    pub fn transcribe(&self, samples: &[f32]) -> String {
        self.transcribe_timed(samples).0
    }

    /// Like [`Transcriber::transcribe`], and when each word was said, in
    /// seconds from the start of `samples`. The times may be fewer than the
    /// words if numbers were written out.
    pub fn transcribe_timed(&self, samples: &[f32]) -> (String, Vec<(f32, f32)>) {
        let listening = self.listening();
        let recognizer = self.recognizer();
        let (text, words) = run_timed(&recognizer, &listening.hotwords, samples, PADDING);
        let text = self.checked(&recognizer, &listening.hotwords, samples, text);
        let text = match &listening.sounds_like {
            Some(sounds_like) => sounds_like.correct(&text, &self.tokenizer),
            None => text,
        };
        (text, words)
    }

    /// Asks again where the first answer is doubtful.
    fn checked(
        &self,
        recognizer: &OfflineRecognizer,
        hotwords: &str,
        samples: &[f32],
        mut text: String,
    ) -> String {
        let suspicious = samples.len() > STT_RATE as usize / 2;
        if text.is_empty() && suspicious {
            // Nothing at all from half a second of voice: try again.
            text = run(recognizer, hotwords, samples, PADDING / 2);
        }
        let Some(verbatim) = &self.verbatim else {
            return text;
        };
        if text.is_empty() && suspicious {
            let words = run(verbatim, "", samples, PADDING / 2);
            // The main model often hears nothing in a single short word;
            // noise can turn into a stray word too, but mostly a filler.
            return if words.contains(' ') || !is_filler(&words) {
                capitalized(&words)
            } else {
                text
            };
        }
        if text.contains(|c: char| c.is_ascii_digit()) {
            let words = run(verbatim, "", samples, PADDING / 2);
            return numbers::as_said(&text, &words);
        }
        text
    }
}

/// Words that noise and breathing turn into, which are not worth saying on
/// their own.
/// Whether `text` stops halfway through a sentence: on a comma, or on a
/// word sentences do not end on.
fn unfinished(text: &str) -> bool {
    let text = text.trim();
    if text.ends_with(',') {
        return true;
    }
    let last = text.split_whitespace().last().unwrap_or("").to_lowercase();
    let last = last
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
        .replace('’', "'");
    if NEVER_LAST.contains(&last.as_str()) {
        return true;
    }
    !text.ends_with(['.', '?', '!']) && UNFINISHED.contains(&last.as_str())
}

fn is_filler(word: &str) -> bool {
    const FILLERS: [&str; 16] = [
        "", "oh", "uh", "um", "ah", "eh", "hm", "hmm", "mm", "a", "i", "the", "but", "and", "huh",
        "er",
    ];
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    FILLERS.contains(&word.as_str())
}

/// The second recognizer writes in lower case, without a full stop.
fn capitalized(words: &str) -> String {
    let mut chars = words.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut text: String = first.to_uppercase().chain(chars).collect();
    if !text.ends_with(['.', '?', '!']) {
        text.push('.');
    }
    text
}

/// Parakeet, decoding the fastest way, or with beam search, which words to
/// listen for need.
fn load_recognizer(dir: &Path, threads: i32, beam: bool) -> Result<OfflineRecognizer> {
    let mut config = OfflineRecognizerConfig::default();
    let model = &mut config.model_config;
    model.transducer.encoder = Some(find_onnx(dir, "encoder", true)?);
    model.transducer.decoder = Some(find_onnx(dir, "decoder", true)?);
    model.transducer.joiner = Some(find_onnx(dir, "joiner", true)?);
    model.tokens = Some(required(dir, "tokens.txt")?);
    model.model_type = Some("nemo_transducer".into());
    model.num_threads = threads;
    if beam {
        config.decoding_method = Some("modified_beam_search".into());
        config.max_active_paths = BEAM;
        config.hotwords_score = HOTWORDS_SCORE;
    } else {
        config.decoding_method = Some("greedy_search".into());
    }
    OfflineRecognizer::create(&config)
        .ok_or_else(|| anyhow!("could not load the speech model in {}", dir.display()))
}

fn load_verbatim(models_root: &Path, threads: i32) -> Result<OfflineRecognizer> {
    let dir = models_root.join(VERBATIM_MODEL);
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.nemo_ctc.model = Some(required(&dir, "model.int8.onnx")?);
    config.model_config.tokens = Some(required(&dir, "tokens.txt")?);
    config.model_config.num_threads = threads;
    config.decoding_method = Some("greedy_search".into());
    OfflineRecognizer::create(&config).ok_or_else(|| anyhow!("could not load {}", dir.display()))
}

fn run(recognizer: &OfflineRecognizer, hotwords: &str, samples: &[f32], padding: usize) -> String {
    run_timed(recognizer, hotwords, samples, padding).0
}

/// The text, and the start and end of each word in `samples` (seconds).
fn run_timed(
    recognizer: &OfflineRecognizer,
    hotwords: &str,
    samples: &[f32],
    padding: usize,
) -> (String, Vec<(f32, f32)>) {
    if samples.is_empty() {
        return (String::new(), Vec::new());
    }
    // A single invalid sample would abort the whole process inside the
    // recognizer.
    let silence = || std::iter::repeat_n(0.0, padding);
    let valid = samples.iter().map(|s| {
        if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    });
    let samples: Vec<f32> = silence().chain(valid).chain(silence()).collect();
    let stream = if hotwords.is_empty() {
        recognizer.create_stream()
    } else {
        recognizer.create_stream_with_hotwords(hotwords)
    };
    stream.accept_waveform(STT_RATE as i32, &samples);
    recognizer.decode(&stream);
    let Some(result) = stream.get_result() else {
        return (String::new(), Vec::new());
    };
    let text = result.text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Noise sometimes yields a lone full stop.
    if !text.chars().any(char::is_alphanumeric) {
        return (String::new(), Vec::new());
    }
    let mut words: Vec<(f32, f32)> = Vec::new();
    let shift = padding as f32 / STT_RATE as f32;
    if let (Some(times), Some(lengths)) = (&result.timestamps, &result.durations) {
        for (n, token) in result.tokens.iter().enumerate() {
            let (Some(&at), Some(&length)) = (times.get(n), lengths.get(n)) else {
                break;
            };
            let (start, end) = (at - shift, at - shift + length.max(0.04));
            // Pieces of a word follow it without a space.
            match words.last_mut() {
                Some(word) if !token.starts_with(' ') => word.1 = end,
                _ => words.push((start, end)),
            }
        }
    }
    (text, words)
}

/// Creates the voice activity detector.
pub(crate) fn load_vad(models_root: &Path, min_silence: f32) -> Result<VoiceActivityDetector> {
    let mut config = VadModelConfig::default();
    config.silero_vad.model = Some(required(models_root, VAD_MODEL)?);
    config.silero_vad.threshold = 0.5;
    config.silero_vad.min_silence_duration = min_silence;
    config.silero_vad.min_speech_duration = 0.1;
    config.silero_vad.window_size = WINDOW as i32;
    // Phrase length is limited by `Endpointer`, not here.
    config.silero_vad.max_speech_duration = 3600.0;
    config.sample_rate = STT_RATE as i32;
    config.num_threads = 1;
    config.provider = Some("cpu".into());
    VoiceActivityDetector::create(&config, 60.0)
        .ok_or_else(|| anyhow!("could not load the voice detector"))
}

/// What to do after one more window of audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Nothing is being said.
    Quiet,
    Started,
    Speaking,
    /// A pause began; the phrase may be over.
    Pausing,
    /// The phrase is over.
    Ended,
    /// It was too short to be a word.
    Discard,
    /// The phrase is too long and must be cut now.
    TooLong,
}

/// Decides where phrases start and end.
struct Endpointer {
    pause: f32,
    /// What was heard so far stops halfway: wait longer for the rest.
    unfinished: bool,
    speaking: bool,
    /// Seconds in the current phrase: total, voiced, and silent at its end.
    length: f32,
    voiced: f32,
    silence: f32,
}

impl Endpointer {
    fn new() -> Self {
        Self {
            pause: DEFAULT_PAUSE_SECS,
            unfinished: false,
            speaking: false,
            length: 0.0,
            voiced: 0.0,
            silence: 0.0,
        }
    }

    fn step(&mut self, voice: bool) -> Step {
        if !self.speaking {
            if !voice {
                return Step::Quiet;
            }
            self.speaking = true;
            self.length = WINDOW_SECS;
            self.voiced = WINDOW_SECS;
            self.silence = 0.0;
            return Step::Started;
        }
        self.length += WINDOW_SECS;
        if voice {
            self.voiced += WINDOW_SECS;
            self.silence = 0.0;
            self.unfinished = false;
            if self.length >= MAX_PHRASE_SECS {
                return Step::TooLong;
            }
            return Step::Speaking;
        }
        let before = self.silence;
        self.silence = if before == 0.0 { VAD_LAG_SECS } else { before } + WINDOW_SECS;
        let pause = if self.length >= LONG_PHRASE_SECS {
            SHORT_PAUSE_SECS.min(self.pause)
        } else {
            self.pause
        };
        let pause = if self.unfinished {
            pause + UNFINISHED_EXTRA_SECS
        } else {
            pause
        };
        if self.silence >= pause {
            self.speaking = false;
            self.unfinished = false;
            if self.voiced < MIN_SPEECH_SECS {
                Step::Discard
            } else {
                Step::Ended
            }
        } else if before < EAGER_SECS
            && self.silence >= EAGER_SECS
            && self.voiced >= MIN_SPEECH_SECS
        {
            Step::Pausing
        } else {
            Step::Speaking
        }
    }

    /// The phrase was cut; `seconds` of it carry over into the next one.
    fn carry_over(&mut self, seconds: f32) {
        self.length = seconds;
        self.voiced = seconds;
    }
}

/// Listens to a live stream and recognizes it phrase by phrase.
pub struct PhraseListener {
    transcriber: Arc<Transcriber>,
    vad: VoiceActivityDetector,
    /// Converts from the given input rate.
    resampler: Option<(u32, LinearResampler)>,
    /// Audio at [`STT_RATE`] that does not fill a window yet.
    incoming: Vec<f32>,
    endpointer: Endpointer,
    /// The phrase in progress, or the most recent audio between phrases.
    phrase: Vec<f32>,
    /// Text recognized early, while waiting for the pause to end, and how
    /// much of the phrase it heard.
    eager: Option<(String, Option<Arc<Melody>>)>,
    eager_length: usize,
    /// The loudest recent window, and the noise between words, for making
    /// quiet microphones louder.
    peak: f32,
    noise: f32,
}

impl PhraseListener {
    pub fn load(models_root: &Path, transcriber: Arc<Transcriber>) -> Result<Self> {
        Ok(Self {
            transcriber,
            vad: load_vad(models_root, VAD_LAG_SECS).context("speech recognition")?,
            resampler: None,
            incoming: Vec::new(),
            endpointer: Endpointer::new(),
            phrase: Vec::new(),
            eager: None,
            eager_length: 0,
            peak: 0.0,
            noise: f32::MAX,
        })
    }

    /// Makes a window of a quiet microphone louder, as far as its loudest
    /// recent sound allows. Returns whether it is much louder than the
    /// noise.
    fn level(&mut self, window: &mut [f32]) -> bool {
        let peak = window.iter().fold(0f32, |p, s| p.max(s.abs()));
        let level = (window.iter().map(|s| s * s).sum::<f32>() / window.len() as f32).sqrt();
        self.peak = (self.peak * PEAK_MEMORY).max(peak);
        self.noise = (self.noise * NOISE_RISE).min(level.max(1e-7));
        let gain = (SPEECH_PEAK / self.peak.max(1e-6))
            .min(NOISE_LEVEL / self.noise)
            .clamp(1.0, MAX_GAIN);
        if gain > 1.0 {
            window.iter_mut().for_each(|s| *s *= gain);
        }
        // Louder than the noise, and loud enough to be heard at all.
        level > self.noise * LOUD_OVER_NOISE && level * gain > NOISE_LEVEL
    }

    /// Whether the audio after the early guess holds more than the pause:
    /// a word the detector took for silence.
    fn spoke_after_guess(&self) -> bool {
        let level = |part: &[f32]| {
            (part.iter().map(|s| s * s).sum::<f32>() / part.len().max(1) as f32).sqrt()
        };
        let after = &self.phrase[self.eager_length.min(self.phrase.len())..];
        if after.len() < WINDOW {
            return false;
        }
        // The quietest 100 ms of the phrase is the noise.
        let quietest = self
            .phrase
            .chunks(STT_RATE as usize / 10)
            .filter(|c| c.len() == STT_RATE as usize / 10)
            .map(level)
            .fold(f32::MAX, f32::min);
        let loudest_after = after.chunks(WINDOW).map(level).fold(0.0, f32::max);
        quietest < f32::MAX && loudest_after > quietest * STILL_SPEAKING
    }

    /// Recognizes the phrase so far, and keeps how it was said.
    fn heard(&self) -> (String, Option<Arc<Melody>>) {
        let (text, words) = self.transcriber.transcribe_timed(&self.phrase);
        let melody = (!text.is_empty()).then(|| {
            Arc::new(Melody {
                audio: self.phrase.clone(),
                words,
            })
        });
        (text, melody)
    }

    fn resample(&mut self, sample_rate: u32, samples: &[f32]) {
        // The resampler returns garbage for an empty chunk.
        if samples.is_empty() {
            return;
        }
        if sample_rate == STT_RATE {
            self.incoming.extend_from_slice(samples);
            return;
        }
        if self.resampler.as_ref().map(|(rate, _)| *rate) != Some(sample_rate) {
            self.resampler = LinearResampler::create(sample_rate as i32, STT_RATE as i32)
                .map(|resampler| (sample_rate, resampler));
        }
        if let Some((_, resampler)) = &self.resampler {
            self.incoming.extend(resampler.resample(samples, false));
        }
    }
}

impl SpeechToText for PhraseListener {
    fn accept(&mut self, sample_rate: u32, samples: &[f32]) -> Vec<Hypothesis> {
        if sample_rate == 0 {
            return Vec::new();
        }
        self.resample(sample_rate, samples);
        let incoming = std::mem::take(&mut self.incoming);
        let mut heard = Vec::new();
        let (windows, rest) = incoming.as_chunks::<WINDOW>();
        for (index, window) in windows.iter().enumerate() {
            let mut window = *window;
            let loud = self.level(&mut window);
            let window = &window;
            self.vad.accept_waveform(window);
            let voice = self.vad.detected() || loud;
            // Only the live state is used, not the detector's own segments.
            self.vad.clear();
            self.phrase.extend_from_slice(window);

            let step = self.endpointer.step(voice);
            let (text, is_final, melody) = match step {
                Step::Quiet => {
                    let extra = self.phrase.len().saturating_sub(PRE_ROLL);
                    self.phrase.drain(..extra);
                    continue;
                }
                Step::Started => (String::new(), false, None),
                Step::Speaking => {
                    if !voice || self.eager.take().is_none() {
                        continue;
                    }
                    // The speaker went on after a short pause.
                    (String::new(), false, None)
                }
                Step::Pausing => {
                    let heard = self.heard();
                    self.endpointer.unfinished = unfinished(&heard.0);
                    self.eager = Some(heard.clone());
                    self.eager_length = self.phrase.len();
                    (heard.0, false, heard.1)
                }
                Step::Ended => {
                    let heard = match self.eager.take() {
                        Some(heard) if !self.spoke_after_guess() => heard,
                        _ => self.heard(),
                    };
                    self.phrase.clear();
                    (heard.0, true, heard.1)
                }
                Step::Discard => {
                    self.eager = None;
                    self.phrase.clear();
                    (String::new(), true, None)
                }
                Step::TooLong => {
                    self.eager = None;
                    let rest = self.phrase.split_off(quietest_cut(&self.phrase));
                    let heard = self.heard();
                    self.endpointer
                        .carry_over(rest.len() as f32 / STT_RATE as f32);
                    self.phrase = rest;
                    (heard.0, true, heard.1)
                }
            };
            let waiting = incoming.len() - (index + 1) * WINDOW;
            heard.push(Hypothesis {
                text,
                is_final,
                seconds_since_last_word: self.endpointer.silence + waiting as f32 / STT_RATE as f32,
                melody,
            });
        }
        self.incoming = rest.to_vec();
        heard
    }

    fn reset(&mut self) {
        let pause = self.endpointer.pause;
        self.endpointer = Endpointer::new();
        self.endpointer.pause = pause;
        self.vad.reset();
        self.resampler = None;
        self.incoming.clear();
        self.phrase.clear();
        self.eager = None;
    }

    fn set_pause(&mut self, seconds: f32) {
        self.endpointer.pause = seconds.clamp(0.2, 2.0);
    }
}

/// The middle of the quietest 100 ms in the last three seconds: the most
/// likely gap between two words.
pub(crate) fn quietest_cut(samples: &[f32]) -> usize {
    const SPAN: usize = STT_RATE as usize / 10;
    let from = samples.len().saturating_sub(STT_RATE as usize * 3);
    samples[from..]
        .as_chunks::<SPAN>()
        .0
        .iter()
        .map(|chunk| chunk.iter().map(|s| s * s).sum::<f32>())
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(samples.len(), |(index, _)| from + index * SPAN + SPAN / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `seconds` of voice or silence; returns the steps other than
    /// `Quiet` and `Speaking`.
    fn feed(e: &mut Endpointer, voice: bool, seconds: f32) -> Vec<Step> {
        (0..(seconds / WINDOW_SECS).round() as usize)
            .map(|_| e.step(voice))
            .filter(|s| !matches!(s, Step::Quiet | Step::Speaking))
            .collect()
    }

    #[test]
    fn stray_words_are_told_from_real_ones() {
        assert!(is_filler("uh"));
        assert!(is_filler(" Oh. "));
        assert!(!is_filler("no"));
        assert_eq!(capitalized("left"), "Left.");
        assert_eq!(capitalized("why?"), "Why?");
    }

    #[test]
    fn a_pause_ends_the_phrase() {
        let mut e = Endpointer::new();
        assert_eq!(feed(&mut e, false, 1.0), []);
        assert_eq!(feed(&mut e, true, 1.0), [Step::Started]);
        // A short hesitation does not.
        assert_eq!(feed(&mut e, false, 0.3), [Step::Pausing]);
        assert_eq!(feed(&mut e, true, 1.0), []);
        assert_eq!(feed(&mut e, false, 1.0), [Step::Pausing, Step::Ended]);
        assert_eq!(feed(&mut e, true, 0.5), [Step::Started]);
    }

    #[test]
    fn a_sentence_left_halfway_waits_longer() {
        assert!(unfinished("I'll say words like Roblox or"));
        assert!(unfinished("to see if it can understand if I'm"));
        assert!(unfinished("to see if it can understand if I'm."));
        assert!(!unfinished("That's what it is."));
        assert!(unfinished("Well,"));
        assert!(!unfinished("I'll say words like Roblox."));
        assert!(!unfinished("Mann Co store"));
        assert!(!unfinished(""));
        let mut e = Endpointer::new();
        feed(&mut e, true, 1.0);
        e.unfinished = true;
        assert_eq!(feed(&mut e, false, 1.0), [Step::Pausing]);
        assert_eq!(feed(&mut e, false, 0.6).last(), Some(&Step::Ended));
    }

    #[test]
    fn clicks_are_discarded() {
        let mut e = Endpointer::new();
        assert_eq!(feed(&mut e, true, 0.1), [Step::Started]);
        assert_eq!(feed(&mut e, false, 1.0), [Step::Discard]);
    }

    #[test]
    fn long_phrases_end_at_short_pauses_and_are_never_endless() {
        let mut e = Endpointer::new();
        feed(&mut e, true, 11.0);
        assert_eq!(feed(&mut e, false, 0.4), [Step::Pausing, Step::Ended]);
        let steps = feed(&mut e, true, 16.0);
        assert_eq!(steps[..2], [Step::Started, Step::TooLong]);
    }

    #[test]
    fn the_cut_lands_in_the_gap() {
        let mut samples = vec![0.5; STT_RATE as usize * 5];
        samples[60_800..64_000].fill(0.0);
        let cut = quietest_cut(&samples);
        assert!((60_800..64_000).contains(&cut), "{cut}");
    }
}

#[cfg(test)]
mod hearing {
    use super::*;
    use crate::tts::{VoiceModel, VoiceParams};

    const SINGLE: &[&str] = &[
        "Yes.", "No.", "Okay.", "Hi.", "Wait.", "Go.", "Thanks.", "Stop.", "Left.", "Right.",
        "Help.", "Nice.",
    ];
    const UNCOMMON: &[&str] = &[
        "Push the payload past the second checkpoint.",
        "The quokka ate a kumquat.",
        "Equip the plasma rifle and flank them.",
        "Is the server lagging again?",
        "Heal me, I'm low.",
        "That was a sick headshot.",
        "My ping is terrible tonight.",
        "Drop the sniper and grab the rocket launcher.",
    ];
    const COMMON: &[&str] = &[
        "I think we should go left at the next door.",
        "Can you hear me now?",
        "Please pass me the water bottle.",
        "We need three more players before we start.",
        "That was a really good game, thanks for playing.",
        "Where did you put my keys?",
    ];

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|w| !w.is_empty())
            .collect()
    }

    fn errors(want: &[String], got: &[String]) -> usize {
        let mut row: Vec<usize> = (0..=got.len()).collect();
        for (i, w) in want.iter().enumerate() {
            let mut prev = row[0];
            row[0] = i + 1;
            for (j, g) in got.iter().enumerate() {
                let next = (row[j + 1] + 1)
                    .min(row[j] + 1)
                    .min(prev + usize::from(w != g));
                prev = row[j + 1];
                row[j + 1] = next;
            }
        }
        row[got.len()]
    }

    /// Says phrases with built-in voices, quietly and normally, with a
    /// little noise, and counts what the listener gets wrong:
    /// `TRANSMOGRIFY_MODELS`.
    #[test]
    #[ignore]
    fn what_is_heard() {
        let models = std::path::PathBuf::from(std::env::var("TRANSMOGRIFY_MODELS").unwrap());
        let transcriber = Arc::new(Transcriber::load(&models, 2).unwrap());
        // Words to listen for, separated by commas, should not change how
        // the rest is heard.
        if let Ok(words) = std::env::var("HEARING_WORDS") {
            let words: Vec<String> = words.split(',').map(String::from).collect();
            transcriber.listen_for(&words).unwrap();
        }
        let mut voice = VoiceModel::Supertonic.load(&models, 2, false).unwrap();
        let rate = voice.sample_rate();
        let mut seed = 7u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 9) as f32 / (1 << 22) as f32 - 1.0
        };
        let mut report = String::new();
        let hard = std::env::var_os("HEARING_HARD").is_some();
        let conditions: &[(f32, f32, f32, &str)] = if hard {
            &[
                (0.5, 1.2, 0.02, "fast+noisy"),
                (0.015, 1.2, 0.003, "fast+very quiet"),
            ]
        } else {
            &[(0.5, 1.0, 0.002, "normal"), (0.04, 1.0, 0.002, "quiet")]
        };
        for &(level, speed, hiss, name) in conditions {
            for (kind, phrases) in [
                ("single", SINGLE),
                ("uncommon", UNCOMMON),
                ("common", COMMON),
            ] {
                let (mut wrong, mut total, mut missed, mut split) = (0, 0, 0, 0);
                let mut listener = PhraseListener::load(&models, transcriber.clone()).unwrap();
                for (n, phrase) in phrases.iter().enumerate() {
                    if std::env::var("HEARING_ONLY").is_ok_and(|only| !phrase.contains(&only)) {
                        continue;
                    }
                    let params = VoiceParams {
                        speaker: (n % 6) as i32,
                        speed,
                        ..VoiceParams::default()
                    };
                    // Voices differ a little each time: keep what was said.
                    let cache = std::env::var("HEARING_CACHE").ok().map(|dir| {
                        std::path::Path::new(&dir).join(format!("{speed}-{kind}-{n}.wav"))
                    });
                    let said = match cache.as_ref().and_then(|c| crate::wav::read(c).ok()) {
                        Some(audio) => audio.samples,
                        None => {
                            // Only clear speech is a fair test: what the
                            // recognizer gets right when nothing is in the way.
                            let mut best: Option<(usize, Vec<f32>)> = None;
                            for _ in 0..12 {
                                let said = voice.synthesize(phrase, &params).unwrap();
                                let said = crate::utau::bank::resample(&said, rate, STT_RATE);
                                let peak = said.iter().fold(0f32, |p, s| p.max(s.abs()));
                                let sounding =
                                    said.iter().filter(|s| s.abs() > peak * 0.05).count();
                                if peak < 0.01 || sounding < STT_RATE as usize * 3 / 20 {
                                    continue;
                                }
                                let wrong =
                                    errors(&words(phrase), &words(&transcriber.transcribe(&said)));
                                if best.as_ref().is_none_or(|(w, _)| wrong < *w) {
                                    best = Some((wrong, said));
                                }
                                if wrong == 0 {
                                    break;
                                }
                            }
                            let Some((_, said)) = best else {
                                println!("  (the voice could not say {phrase:?})");
                                continue;
                            };
                            if let Some(cache) = &cache {
                                crate::wav::write(cache, &said, STT_RATE).unwrap();
                            }
                            said
                        }
                    };
                    let peak = said.iter().fold(0f32, |p, s| p.max(s.abs())).max(1e-6);
                    let mut audio: Vec<f32> = vec![0.0; STT_RATE as usize];
                    audio.extend(said.iter().map(|s| s / peak * level));
                    audio.extend(vec![0.0; STT_RATE as usize * 3 / 2]);
                    for s in &mut audio {
                        *s += noise() * hiss;
                    }
                    let mut heard = Vec::new();
                    for chunk in audio.chunks(320) {
                        for h in listener.accept(STT_RATE, chunk) {
                            if h.is_final && !h.text.is_empty() {
                                heard.push(h.text);
                            }
                        }
                    }
                    let want = words(phrase);
                    let got = words(&heard.join(" "));
                    if heard.is_empty() {
                        missed += 1;
                    }
                    if heard.len() > 1 {
                        split += 1;
                    }
                    wrong += errors(&want, &got);
                    total += want.len();
                    if want != got {
                        report.push_str(&format!("  [{name} {kind}] {phrase} -> {heard:?}\n"));
                    }
                }
                report.push_str(&format!(
                    "{name} {kind}: {:.0}% words wrong, {missed} missed, {split} split\n",
                    wrong as f32 * 100.0 / total as f32
                ));
            }
        }
        println!("{report}");
    }
}

#[cfg(test)]
mod custom_words {
    use super::*;
    use crate::tts::{VoiceModel, VoiceParams};

    /// Says sentences with names and game terms in them, and prints what
    /// is heard without and with those words listened for. Models are in
    /// `TRANSMOGRIFY_MODELS`; `HOTWORDS_SCORE` sets how hard they are
    /// listened for.
    #[test]
    #[ignore]
    fn custom_words_are_heard() {
        const WORDS: &[&str] = &[
            "Kousei",
            "Nykouu",
            "VRChat",
            "Ubercharge",
            "Dustbowl",
            "Transmogrify",
            "Saxton Hale",
            "Gravelpit",
            "Pyro",
            "Hightower",
            "Mann Co",
            "Aimbot",
        ];
        const SAID: &[&str] = &[
            "Hey Kousei, are you joining the VRChat lobby?",
            "Nykouu just respawned on Dustbowl.",
            "Pop the Ubercharge on me now.",
            "Transmogrify is running again.",
            "Saxton Hale is on Gravelpit tonight.",
            "Watch out for the Pyro on Hightower.",
            "I bought a key from the Mann Co store.",
            "That guy is using an aimbot.",
            "The weather is nice today, isn't it?",
            "Can you send me the file after lunch?",
        ];
        let models = std::path::PathBuf::from(std::env::var("TRANSMOGRIFY_MODELS").unwrap());
        let words: Vec<String> = WORDS.iter().map(|w| w.to_string()).collect();
        let plain = Transcriber::load(&models, 2).unwrap();
        let listening = Transcriber::load(&models, 2).unwrap();
        listening.listen_for(&words).unwrap();
        let mut voice = VoiceModel::Supertonic.load(&models, 2, false).unwrap();
        let (mut before, mut after) = (0, 0);
        for (n, said) in SAID.iter().enumerate() {
            let params = VoiceParams {
                speaker: (n % 6) as i32,
                ..VoiceParams::default()
            };
            let audio = voice.synthesize(said, &params).unwrap();
            let audio = crate::utau::bank::resample(&audio, voice.sample_rate(), STT_RATE);
            // To play them to the app.
            if let Ok(dir) = std::env::var("CUSTOM_WORDS_SAVE") {
                let path = std::path::Path::new(&dir).join(format!("said-{n}.wav"));
                crate::wav::write(&path, &audio, STT_RATE).unwrap();
            }
            let started = std::time::Instant::now();
            let heard = plain.transcribe(&audio);
            let plain_ms = started.elapsed().as_millis();
            let started = std::time::Instant::now();
            let with = listening.transcribe(&audio);
            let with_ms = started.elapsed().as_millis();
            let right = |text: &str| {
                WORDS
                    .iter()
                    .filter(|w| said.contains(*w) && text.contains(*w))
                    .count()
            };
            before += right(&heard);
            after += right(&with);
            println!("SAID  {said}\nPLAIN {heard} ({plain_ms} ms)\nWORDS {with} ({with_ms} ms)\n");
        }
        let total: usize = SAID
            .iter()
            .map(|said| WORDS.iter().filter(|w| said.contains(*w)).count())
            .sum();
        println!("words written right: {before} of {total} before, {after} after");
    }
}
