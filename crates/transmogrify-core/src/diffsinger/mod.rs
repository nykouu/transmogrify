//! DiffSinger voicebanks, as OpenUtau uses them: neural singing voices that
//! are given phonemes with their lengths and a pitch curve, and sing them.
//!
//! The words and their times come from what was said, and the pitch from
//! how it was said, as for UTAU banks; the phonemes are English where the
//! bank knows English, and otherwise Japanese, as English is said in
//! katakana. The networks run in a process of their own ([`host`]), on the
//! ONNX Runtime that RVC voices use.
//!
//! The way the networks are fed follows OpenUtau's DiffSinger renderer
//! (MIT).

pub mod host;
mod render;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::utau::phonemes::{is_vowel, morae};

/// The bank's settings, `dsconfig.yaml`. Only what is used here.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(crate) struct Config {
    pub phonemes: String,
    pub languages: Option<String>,
    pub acoustic: Option<String>,
    pub vocoder: Option<String>,
    pub speakers: Option<Vec<String>>,
    #[serde(alias = "hiddenSize")]
    pub hidden_size: usize,
    pub use_continuous_acceleration: bool,
    #[serde(alias = "use_shallow_diffusion")]
    pub use_variable_depth: bool,
    pub max_depth: f64,
    pub sample_rate: u32,
    pub hop_size: u32,
    pub mel_base: String,
    pub augmentation_args: Option<Augmentation>,
    // The variance model's own settings.
    pub linguistic: Option<String>,
    pub variance: Option<String>,
    pub dur: Option<String>,
    pub predict_dur: bool,
    pub predict_energy: bool,
    pub predict_breathiness: bool,
    pub predict_voicing: bool,
    pub predict_tension: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            phonemes: "phonemes.txt".into(),
            languages: None,
            acoustic: None,
            vocoder: None,
            speakers: None,
            hidden_size: 256,
            use_continuous_acceleration: false,
            use_variable_depth: false,
            max_depth: 0.0,
            sample_rate: 44_100,
            hop_size: 512,
            mel_base: "10".into(),
            augmentation_args: None,
            linguistic: None,
            variance: None,
            dur: None,
            predict_dur: true,
            predict_energy: true,
            predict_breathiness: true,
            predict_voicing: false,
            predict_tension: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Augmentation {
    pub random_pitch_shifting: Option<PitchShifting>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PitchShifting {
    pub range: Vec<f32>,
}

/// A vocoder's `vocoder.yaml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(crate) struct VocoderConfig {
    pub model: String,
    pub sample_rate: u32,
    pub hop_size: u32,
    pub num_mel_bins: usize,
    pub mel_base: String,
}

impl Default for VocoderConfig {
    fn default() -> Self {
        Self {
            model: "model.onnx".into(),
            sample_rate: 44_100,
            hop_size: 512,
            num_mel_bins: 128,
            mel_base: "10".into(),
        }
    }
}

/// Settings files are small; anything larger is not one.
const MAX_SETTINGS: u64 = 4 * 1024 * 1024;

pub(crate) fn read_small(path: &Path) -> Result<String> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("there is no {}", path.display()))?
        .len();
    if size > MAX_SETTINGS {
        bail!("{} is too large", path.display());
    }
    Ok(std::fs::read_to_string(path)?)
}

pub(crate) fn read_config(folder: &Path) -> Result<Config> {
    let path = folder.join("dsconfig.yaml");
    serde_yaml_ng::from_str(&read_small(&path)?)
        .with_context(|| format!("cannot read {}", path.display()))
}

/// A file named in a bank's settings, which must stay inside the bank.
pub(crate) fn inside(bank: &Path, folder: &Path, name: &str) -> Result<PathBuf> {
    let path = name
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .fold(folder.to_path_buf(), |path, part| {
            if part == ".." {
                path.parent().map_or(path.clone(), Path::to_path_buf)
            } else {
                path.join(part)
            }
        });
    if !path.starts_with(bank) {
        bail!("{name} is outside the voicebank");
    }
    Ok(path)
}

/// Phoneme names and their numbers: `.json` (a map) or a list, one a line.
pub(crate) fn read_phonemes(path: &Path) -> Result<HashMap<String, i64>> {
    let text = read_small(path)?;
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        return serde_json::from_str(&text)
            .with_context(|| format!("cannot read {}", path.display()));
    }
    Ok(text
        .lines()
        .enumerate()
        .map(|(i, line)| (line.trim_end_matches('\r').to_string(), i as i64))
        .collect())
}

/// True if `folder` holds a DiffSinger voicebank rather than an UTAU one.
pub fn is_bank(folder: &Path) -> bool {
    folder.join("dsconfig.yaml").is_file()
}

/// Where a bank's vocoder is: its own, in `dsvocoder`. Banks that name one
/// to be installed apart (OpenUtau's dependencies) are not supported yet.
pub(crate) fn vocoder_folder(bank: &Path, config: &Config) -> Result<PathBuf> {
    let own = bank.join("dsvocoder");
    if own.join("vocoder.yaml").is_file() {
        return Ok(own);
    }
    match &config.vocoder {
        Some(name) if !name.is_empty() => bail!(
            "this voicebank needs the vocoder “{name}”, which it does not include; \
             voicebanks that bring their own vocoder work"
        ),
        _ => bail!("this voicebank has no vocoder"),
    }
}

/// How the bank's phonemes are named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Language {
    English,
    /// English said as Japanese.
    Japanese,
}

/// A DiffSinger bank, as far as choosing its phonemes goes.
pub struct DsBank {
    pub folder: PathBuf,
    names: HashMap<String, i64>,
    language: Language,
    /// What the vocoder's frames last, in seconds.
    pub frame: f32,
}

/// English sounds a bank may not have, and what to say instead.
const STAND_INS: [(&str, &[&str]); 9] = [
    ("hh", &["h"]),
    ("ax", &["ah"]),
    ("dx", &["d", "t"]),
    ("zh", &["sh", "jh", "z"]),
    ("oy", &["ow"]),
    ("aw", &["aa"]),
    ("ng", &["n"]),
    ("dh", &["d", "th"]),
    ("th", &["s", "t"]),
];

impl DsBank {
    pub fn open(folder: &Path) -> Result<Self> {
        let config = read_config(folder)?;
        let names = read_phonemes(&inside(folder, folder, &config.phonemes)?)?;
        if config.acoustic.is_none() {
            bail!("this voicebank has no acoustic model");
        }
        let vocoder = vocoder_folder(folder, &config)?;
        let vocoder: VocoderConfig =
            serde_yaml_ng::from_str(&read_small(&vocoder.join("vocoder.yaml"))?)
                .context("cannot read the vocoder's settings")?;
        if vocoder.sample_rate != config.sample_rate || vocoder.hop_size != config.hop_size {
            bail!("the voicebank and its vocoder do not match");
        }
        let has = |phone: &str| {
            ["en/", ""]
                .iter()
                .any(|p| names.contains_key(&format!("{p}{phone}")))
        };
        let language = if ["aa", "iy", "uw", "ae"].iter().all(|p| has(p)) {
            Language::English
        } else if ["a", "i", "u", "e", "o"].iter().all(|p| {
            ["ja/", ""]
                .iter()
                .any(|l| names.contains_key(&format!("{l}{p}")))
        }) {
            Language::Japanese
        } else {
            bail!("this voicebank speaks neither English nor Japanese");
        };
        log::info!("DiffSinger voicebank {}: {language:?}", folder.display());
        Ok(Self {
            folder: folder.to_path_buf(),
            names,
            language,
            frame: config.hop_size as f32 / config.sample_rate as f32,
        })
    }

    /// The bank's name for a sound, in the bank's language.
    fn name(&self, phone: &str) -> Option<String> {
        let prefix = match self.language {
            Language::English => "en/",
            Language::Japanese => "ja/",
        };
        [format!("{prefix}{phone}"), phone.to_string()]
            .into_iter()
            .find(|name| self.names.contains_key(name))
    }

    /// A word's sounds as the bank names them, with how long each is
    /// compared to the others.
    pub(crate) fn sounds(&self, phones: &[&str]) -> Vec<(String, f32)> {
        match self.language {
            Language::English => phones
                .iter()
                .filter_map(|phone| {
                    let name = self.name(phone).or_else(|| {
                        let (_, others) = STAND_INS.iter().find(|(p, _)| p == phone)?;
                        others.iter().find_map(|other| self.name(other))
                    });
                    if name.is_none() {
                        log::debug!("the voicebank cannot say {phone}");
                    }
                    let weight = if is_vowel(phone) { VOWEL } else { CONSONANT };
                    Some((name?, weight))
                })
                .collect(),
            Language::Japanese => {
                let mut out = Vec::new();
                for mora in morae(phones) {
                    if !mora.consonant.is_empty() {
                        if let Some(name) = self.name(mora.consonant) {
                            out.push((name, CONSONANT));
                        }
                    }
                    if mora.bare {
                        continue;
                    }
                    let vowel = if mora.vowel == "n" { "N" } else { mora.vowel };
                    if let Some(name) = self.name(vowel) {
                        out.push((name, VOWEL));
                    }
                }
                out
            }
        }
    }
}

/// Lengths of sounds compared to each other.
const CONSONANT: f32 = 0.5;
const VOWEL: f32 = 1.0;
/// Silence before and after what is sung, in frames, as OpenUtau has.
pub(crate) const HEAD: usize = 8;
pub(crate) const TAIL: usize = 8;
/// The silence phoneme.
pub(crate) const SILENCE: &str = "SP";

/// What to sing: phonemes (as the bank names them) with their lengths in
/// frames, and the pitch of every frame in Hz. `words` counts the phonemes
/// of each word (silences are words too): where the bank can tell how long
/// its sounds should be, they are shared out again within each word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub phonemes: Vec<String>,
    pub durations: Vec<i64>,
    pub f0: Vec<f32>,
    #[serde(default)]
    pub words: Vec<usize>,
}

/// A stretch of sound with its start and end, in seconds, and the number of
/// the word it is in.
pub(crate) struct Timed {
    pub name: String,
    pub start: f32,
    pub end: f32,
    pub word: usize,
}

impl Score {
    /// A score from timed sounds, with silence where there is none, and
    /// `pitch` giving Hz at a time.
    pub(crate) fn new(sounds: &[Timed], frame: f32, pitch: &dyn Fn(f32) -> f32) -> Self {
        let mut phonemes = vec![SILENCE.to_string()];
        let mut durations = vec![HEAD as i64];
        let mut words = vec![1];
        // Frames are counted from the start, so that lengths add up.
        let begin = sounds.first().map_or(0.0, |s| s.start);
        let frames = |t: f32| ((t - begin) / frame).round().max(0.0) as i64;
        let mut done = 0i64;
        let mut word = None;
        for sound in sounds {
            let start = frames(sound.start);
            if start > done {
                phonemes.push(SILENCE.into());
                durations.push(start - done);
                words.push(1);
                done = start;
                word = None;
            }
            if word == Some(sound.word) {
                *words.last_mut().expect("the head is a word") += 1;
            } else {
                words.push(1);
                word = Some(sound.word);
            }
            let end = frames(sound.end).max(done + 1);
            phonemes.push(sound.name.clone());
            durations.push(end - done);
            done = end;
        }
        phonemes.push(SILENCE.into());
        durations.push(TAIL as i64);
        words.push(1);
        let total: i64 = durations.iter().sum();
        let f0 = (0..total)
            .map(|n| pitch(begin + (n as f32 - HEAD as f32) * frame))
            .collect();
        Self {
            phonemes,
            durations,
            f0,
            words,
        }
    }

    /// Where the sound that was asked for starts in what the vocoder makes,
    /// in samples at `rate`.
    pub fn head(&self, frame: f32, rate: u32) -> usize {
        (HEAD as f32 * frame * rate as f32).round() as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_count_frames() {
        let sounds = [
            Timed {
                name: "en/hh".into(),
                start: 0.5,
                end: 0.6,
                word: 0,
            },
            Timed {
                name: "en/ah".into(),
                start: 0.6,
                end: 0.8,
                word: 0,
            },
            Timed {
                name: "en/l".into(),
                start: 1.0,
                end: 1.05,
                word: 1,
            },
        ];
        let score = Score::new(&sounds, 0.01, &|t| 100.0 + t * 100.0);
        assert_eq!(score.phonemes, ["SP", "en/hh", "en/ah", "SP", "en/l", "SP"]);
        assert_eq!(score.durations, [8, 10, 20, 20, 5, 8]);
        assert_eq!(score.words, [1, 2, 1, 1, 1]);
        assert_eq!(score.f0.len(), 71);
        // The first sound starts after the head, at its own time.
        assert!((score.f0[8] - 150.0).abs() < 0.01);
    }

    #[test]
    fn names_stay_inside() {
        let bank = Path::new("/banks/one");
        let variance = bank.join("dsvariance");
        assert_eq!(
            inside(bank, &variance, "../files/a.onnx").unwrap(),
            bank.join("files/a.onnx")
        );
        assert!(inside(bank, &variance, "../../other/a.onnx").is_err());
        assert!(inside(bank, bank, "/etc/passwd").is_ok_and(|p| p == bank.join("etc/passwd")));
    }

    #[test]
    fn archives_say_what_they_hold() {
        let dir = std::env::temp_dir().join(format!("ds-about-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("bank.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        for (name, text) in [
            ("Singer/character.yaml", "name: Singer\n"),
            ("Singer/dsconfig.yaml", "acoustic: a.onnx\n"),
        ] {
            zip.start_file(name, options).unwrap();
            std::io::Write::write_all(&mut zip, text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let about = crate::utau::about(&archive).unwrap();
        assert_eq!(about.name.as_deref(), Some("Singer"));
        assert!(about.diffsinger);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phoneme_lists() {
        let dir = std::env::temp_dir().join(format!("ds-phonemes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.txt"), "SP\nAP\na\r\n").unwrap();
        let list = read_phonemes(&dir.join("p.txt")).unwrap();
        assert_eq!(list["a"], 2);
        std::fs::write(dir.join("p.json"), r#"{"SP": 2, "en/aa": 5}"#).unwrap();
        let map = read_phonemes(&dir.join("p.json")).unwrap();
        assert_eq!(map["en/aa"], 5);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod hearing {
    /// Prints what the speech recognition hears in `HEAR_FILES` (WAV files
    /// separated by `:`), with the models in `TRANSMOGRIFY_MODELS`.
    #[test]
    #[ignore]
    fn hear() {
        let models = std::path::PathBuf::from(std::env::var("TRANSMOGRIFY_MODELS").unwrap());
        let transcriber = crate::stt::Transcriber::load(&models, 2).unwrap();
        for file in std::env::var("HEAR_FILES").unwrap().split(':') {
            let audio = crate::wav::read(std::path::Path::new(file)).unwrap();
            let heard = transcriber.transcribe(&crate::utau::bank::resample(
                &audio.samples,
                audio.sample_rate,
                16_000,
            ));
            println!("{file}: {heard}");
        }
    }
}
