//! UTAU voicebanks as voices: what was said is sung by the voicebank, to the
//! speaker's own melody and rhythm.
//!
//! UTAU itself, and the resamplers that bend its recordings, run on Windows
//! only, so this does the same work itself; see [`render`]. DiffSinger banks
//! (OpenUtau's neural ones) are sung the same way by [`crate::diffsinger`].

pub mod bank;
pub mod phonemes;
pub mod pitch;
pub mod render;

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context as _, Result};

use bank::{Bank, RATE};
use phonemes::{is_vowel, morae, Lexicon, Style};
use render::{Kind, Note};

use crate::spoken::Dictionary;
use crate::tts::{Melody, VoiceBackend, VoiceCaps, VoiceParams};

/// A voicebank to use, and how it follows the speaker.
#[derive(Debug, Clone, PartialEq)]
pub struct UtauSettings {
    pub folder: PathBuf,
    /// Semitones above the voicebank's own pitch.
    pub pitch: f32,
    /// How far the pitch moves, compared to the speaker's.
    pub expression: f32,
}

/// Voicebanks are some hundreds of megabytes; this is far more.
const MAX_BANK_BYTES: u64 = 4_000_000_000;
const MAX_BANK_FILES: usize = 50_000;

/// Copies a voicebank (a folder, or a `.zip` with one) to `to`, which must
/// not exist yet, and makes sure that it can be used. Returns it opened.
pub fn install(source: &Path, to: &Path) -> Result<()> {
    install_with(to, |unpacked| {
        if source.is_dir() {
            let mut budget = (MAX_BANK_BYTES, MAX_BANK_FILES);
            copy_folder(source, unpacked, &mut budget)
        } else {
            unzip(source, "", unpacked)
        }
    })
}

/// Unpacks the voicebank in the folder `inside` of an archive to `to`.
pub fn install_from(archive: &Path, inside: &str, to: &Path) -> Result<()> {
    install_with(to, |unpacked| unzip(archive, inside, unpacked))
}

fn install_with(to: &Path, unpack: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let unpacked = to.with_extension("partial");
    let _ = std::fs::remove_dir_all(&unpacked);
    std::fs::create_dir_all(&unpacked)?;
    let result = (|| {
        unpack(&unpacked)?;
        // The bank may sit in a folder of its own inside.
        let root = bank_root(&unpacked, 0).context("there is no UTAU voicebank in it")?;
        std::fs::rename(&root, to)?;
        if crate::diffsinger::is_bank(to) {
            let roots = crate::diffsinger::vocoders::installed_in();
            crate::diffsinger::vocoders::bring(to, &roots)?;
            crate::diffsinger::DsBank::open(to).map(|_| ())
        } else {
            Bank::open(to).map(|_| ())
        }
    })();
    let _ = std::fs::remove_dir_all(&unpacked);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(to);
    }
    result
}

/// What a voicebank says about itself.
#[derive(Debug, Default)]
pub struct About {
    pub name: Option<String>,
    /// The picture's file extension (lower case) and contents.
    pub image: Option<(String, Vec<u8>)>,
    /// A DiffSinger voicebank rather than an UTAU one.
    pub diffsinger: bool,
}

/// Reads the name and picture of a voicebank (a folder or a `.zip`) without
/// installing it.
pub fn about(source: &Path) -> Result<About> {
    const MAX_TEXT: u64 = 256 * 1024;
    const MAX_IMAGE: u64 = 5 * 1024 * 1024;
    let read = |file: Option<std::fs::File>, limit: u64| -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        file?.take(limit + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= limit).then_some(bytes)
    };
    let image_of = |name: &str, bytes: Option<Vec<u8>>| {
        let extension = Path::new(name).extension()?.to_str()?.to_lowercase();
        let known = matches!(
            extension.as_str(),
            "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp"
        );
        known.then_some((extension, bytes?))
    };
    if source.is_dir() {
        let root = bank_root(source, 0).context("there is no UTAU voicebank in it")?;
        let open = |name: &str| std::fs::File::open(root.join(name)).ok();
        let (name, image) = bank::describe(
            read(open("character.txt"), MAX_TEXT).as_deref(),
            read(open("character.yaml"), MAX_TEXT).as_deref(),
        );
        let image = image.and_then(|image| image_of(&image, read(open(&image), MAX_IMAGE)));
        return Ok(About {
            name,
            image,
            diffsinger: crate::diffsinger::is_bank(&root),
        });
    }
    let file =
        std::fs::File::open(source).with_context(|| format!("cannot open {}", source.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("this is not a zip archive")?;
    let names: Vec<(String, usize)> = (0..archive.len())
        .filter_map(|at| Some((entry_name(archive.by_index_raw(at).ok()?.name_raw())?, at)))
        .collect();
    let marks = ["oto.ini", "character.txt", "character.yaml"];
    let root = names
        .iter()
        .filter(|(name, _)| !name.starts_with("__MACOSX/"))
        .filter_map(|(name, _)| {
            let (folder, file) = name.rsplit_once('/').unwrap_or(("", name));
            marks.contains(&file).then(|| folder.to_string())
        })
        .min_by_key(|folder| {
            (
                folder.matches('/').count() + !folder.is_empty() as usize,
                folder.clone(),
            )
        })
        .context("there is no UTAU voicebank in it")?;
    let mut get = |file: &str, limit: u64| {
        let path = if root.is_empty() {
            file.to_string()
        } else {
            format!("{root}/{file}")
        };
        let path = path.replace("\\", "/");
        let at = names.iter().find(|(name, _)| *name == path)?.1;
        let mut bytes = Vec::new();
        archive
            .by_index(at)
            .ok()?
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 <= limit).then_some(bytes)
    };
    let settings = if root.is_empty() {
        "dsconfig.yaml".to_string()
    } else {
        format!("{root}/dsconfig.yaml")
    };
    let diffsinger = names.iter().any(|(name, _)| *name == settings);
    let txt = get("character.txt", MAX_TEXT);
    let yaml = get("character.yaml", MAX_TEXT);
    let (name, image) = bank::describe(txt.as_deref(), yaml.as_deref());
    let image = image.and_then(|image| {
        let bytes = get(&bank::compose(&image), MAX_IMAGE);
        image_of(&image, bytes)
    });
    Ok(About {
        name,
        image,
        diffsinger,
    })
}

/// An archive entry's name as a plain relative path, if it is one. Older
/// archives name their files in Shift-JIS, and Macs decompose kana.
fn entry_name(raw: &[u8]) -> Option<String> {
    let name = bank::compose(&bank::decode(raw)).replace('\\', "/");
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|p| *p == ".." || *p == "." || p.contains(':'))
    {
        return None;
    }
    Some(parts.join("/") + if name.ends_with('/') { "/" } else { "" })
}

/// The uppermost folder with what a voicebank has at its top.
fn bank_root(folder: &Path, depth: usize) -> Option<PathBuf> {
    let marks = ["oto.ini", "character.txt", "character.yaml"];
    if marks.iter().any(|m| folder.join(m).is_file()) {
        return Some(folder.to_path_buf());
    }
    if depth >= 3 {
        return None;
    }
    let mut folders: Vec<PathBuf> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|item| item.path())
        .filter(|path| path.is_dir() && !path.ends_with("__MACOSX"))
        .collect();
    folders.sort();
    folders.iter().find_map(|f| bank_root(f, depth + 1))
}

pub(crate) fn copy_folder(from: &Path, to: &Path, budget: &mut (u64, usize)) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for item in std::fs::read_dir(from)?.flatten() {
        let kind = item.file_type()?;
        let target = to.join(item.file_name());
        if kind.is_dir() {
            copy_folder(&item.path(), &target, budget)?;
        } else if kind.is_file() {
            let size = item.metadata()?.len();
            if size > budget.0 || budget.1 == 0 {
                bail!("the voicebank is too large");
            }
            *budget = (budget.0 - size, budget.1 - 1);
            std::fs::copy(item.path(), target)?;
        }
    }
    Ok(())
}

/// Unpacks the files under `inside` (a folder in the archive, or "").
pub(crate) fn unzip(source: &Path, inside: &str, to: &Path) -> Result<()> {
    let file =
        std::fs::File::open(source).with_context(|| format!("cannot open {}", source.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("this is not a zip archive")?;
    if archive.len() > MAX_BANK_FILES {
        bail!("the voicebank is too large");
    }
    let mut left = MAX_BANK_BYTES;
    for at in 0..archive.len() {
        let mut entry = archive.by_index(at)?;
        let Some(name) = entry_name(entry.name_raw()) else {
            continue;
        };
        let Some(name) = name.strip_prefix(inside) else {
            continue;
        };
        let path = name
            .split('/')
            .filter(|p| !p.is_empty())
            .fold(to.to_path_buf(), |path, part| path.join(part));
        if entry.is_dir() || name.ends_with('/') || name.is_empty() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&path)?;
        let copied = std::io::copy(&mut (&mut entry).take(left + 1), &mut out)?;
        if copied > left {
            bail!("the voicebank is too large");
        }
        left -= copied;
    }
    Ok(())
}

/// A pause between words longer than this is kept as a pause.
const REST: f32 = 0.18;
/// Lengths of sounds in typed text, in seconds at normal speed.
const CONSONANT: f32 = 0.075;
const VOWEL: f32 = 0.15;
const COMMA: f32 = 0.25;
/// A consonant with no vowel after it takes this share of its word's time
/// (a syllable takes 1), and keeps this much of the vowel a Japanese bank
/// says it with (s).
const BARE_SHARE: f32 = 0.8;
const BARE_VOWEL: f32 = 0.08;
const BARE_LAST: f32 = 0.12;

/// A voicebank with what was worked out about it.
struct Loaded {
    bank: Bank,
    style: Style,
    /// The pitch it was recorded at, in Hz.
    natural: f32,
}

impl Loaded {
    fn open(folder: &Path) -> Result<Self> {
        let bank = Bank::open(folder)?;
        let style = Style::of(&bank);
        let vowels: &[&str] = match style {
            Style::Arpasing => &["aa", "ah", "iy", "eh", "ow", "- aa", "- ah"],
            Style::Japanese { kana: true, .. } => &["あ", "い", "う", "え", "お", "- あ", "a あ"],
            Style::Japanese { .. } => &["a", "i", "u", "e", "o", "- a", "a a"],
        };
        let mut heard = Vec::new();
        for alias in vowels {
            let Some(entry) = bank.find(alias, 60) else {
                continue;
            };
            let Ok(recording) = bank.recording(&entry.file) else {
                continue;
            };
            let at = |ms: f32| ((ms * RATE as f32 / 1000.0) as usize).min(recording.len());
            let start = at(entry.offset + entry.consonant);
            let end = (start + at(300.0)).min(recording.len());
            let small: Vec<f32> = recording[start..end].iter().step_by(4).copied().collect();
            heard.extend(pitch::track(&small, RATE / 4, 110));
        }
        let natural = pitch::median(&heard).unwrap_or(220.0);
        log::info!(
            "voicebank {:?}: {style:?}, recorded at {natural:.0} Hz",
            bank.name
        );
        Ok(Self {
            bank,
            style,
            natural,
        })
    }
}

/// A word with its time.
struct Word {
    phones: Vec<&'static str>,
    start: f32,
    end: f32,
    /// Ends with a mark that asks for a pause, or a question.
    pause: bool,
    question: bool,
}

/// A voicebank of either kind.
enum Voicebank {
    Utau(Loaded),
    DiffSinger(DiffSinger),
}

/// A DiffSinger bank, and the process that sings with it.
struct DiffSinger {
    bank: crate::diffsinger::DsBank,
}

/// DiffSinger banks have no recordings to hear their pitch from; this is in
/// the middle of most voices' range.
const DIFFSINGER_PITCH: f32 = 220.0;

pub struct UtauVoice {
    lexicon: Lexicon,
    dictionary: Dictionary,
    models_root: PathBuf,
    loaded: Option<(PathBuf, Arc<Voicebank>)>,
    singer: Option<crate::diffsinger::host::RemoteSinger>,
}

impl UtauVoice {
    pub fn load(models_root: &Path, lexicon: &Path) -> Result<Self> {
        Ok(Self {
            lexicon: Lexicon::read(lexicon)?,
            dictionary: Dictionary::read(lexicon)?,
            models_root: models_root.to_path_buf(),
            loaded: None,
            singer: None,
        })
    }

    fn bank(&mut self, folder: &Path) -> Result<Arc<Voicebank>> {
        if let Some((known, loaded)) = &self.loaded {
            if known == folder {
                return Ok(loaded.clone());
            }
        }
        let loaded = Arc::new(if crate::diffsinger::is_bank(folder) {
            Voicebank::DiffSinger(DiffSinger {
                bank: crate::diffsinger::DsBank::open(folder)?,
            })
        } else {
            Voicebank::Utau(Loaded::open(folder)?)
        });
        self.loaded = Some((folder.to_path_buf(), loaded.clone()));
        Ok(loaded)
    }

    /// Sings words with a DiffSinger bank.
    fn sing(
        &mut self,
        ds: &DiffSinger,
        words: &[Word],
        line: &dyn Fn(f32) -> f32,
    ) -> Result<Vec<f32>> {
        let mut timed = Vec::new();
        for (number, word) in words.iter().enumerate() {
            let sounds = ds.bank.sounds(&word.phones);
            for ((name, _), (start, end)) in
                sounds
                    .iter()
                    .zip(share(&sounds, word.start, word.end, |(_, weight)| *weight))
            {
                timed.push(crate::diffsinger::Timed {
                    name: name.clone(),
                    start,
                    end,
                    word: number,
                });
            }
        }
        if timed.is_empty() {
            return Ok(Vec::new());
        }
        let score = crate::diffsinger::Score::new(&timed, ds.bank.frame, line);
        if self.singer.is_none() {
            self.singer = Some(crate::diffsinger::host::RemoteSinger::start(
                &self.models_root,
            )?);
        }
        let singer = self.singer.as_mut().expect("started above");
        let result = singer.sing(&ds.bank.folder, score.clone());
        if result.is_err() {
            // Start afresh next time.
            self.singer = None;
        }
        let (rate, samples) = result?;
        // The silence before the first word was for the networks.
        let head = score.head(ds.bank.frame, rate).min(samples.len());
        Ok(bank::resample(&samples[head..], rate, RATE))
    }

    /// The words of `text` with their sounds and times.
    fn words(&self, text: &str, melody: Option<&Melody>, speed: f32) -> Vec<Word> {
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let mut words: Vec<Word> = tokens
            .iter()
            .map(|token| {
                let phones = self
                    .dictionary
                    .respell(token)
                    .split_whitespace()
                    .flat_map(|word| self.lexicon.phones(word))
                    .collect();
                Word {
                    phones,
                    start: 0.0,
                    end: 0.0,
                    pause: token.ends_with([',', '.', '!', '?', ';', ':', '…']),
                    question: token.ends_with('?'),
                }
            })
            .collect();
        let weight = |word: &Word| {
            word.phones
                .iter()
                .map(|p| if is_vowel(p) { VOWEL } else { CONSONANT })
                .sum::<f32>()
                .max(VOWEL)
        };
        match melody {
            Some(melody) => {
                let spans = speech_spans(melody);
                if spans.len() == words.len() {
                    for (word, (start, end)) in words.iter_mut().zip(&spans) {
                        (word.start, word.end) = (*start, *end);
                    }
                } else {
                    // The words were changed after they were heard (numbers
                    // written out): spread them over the time there was
                    // speech, leaving the pauses where they were.
                    let weights: Vec<f32> = words.iter().map(weight).collect();
                    let total: f32 = weights.iter().sum();
                    let spoken: f32 = spans.iter().map(|(a, b)| b - a).sum();
                    let at = |share: f32| {
                        let mut left = share * spoken;
                        for (start, end) in &spans {
                            if left <= end - start {
                                return start + left;
                            }
                            left -= end - start;
                        }
                        spans.last().map_or(0.0, |s| s.1)
                    };
                    let mut done = 0.0;
                    for (word, weight) in words.iter_mut().zip(weights) {
                        let from = at(done / total);
                        done += weight;
                        // Not across a pause.
                        let to = at(done / total - 1e-4);
                        let to = spans
                            .iter()
                            .find(|(a, b)| (*a..=*b).contains(&from))
                            .map_or(to, |(_, end)| to.min(*end));
                        (word.start, word.end) = (from, to.max(from + 0.05));
                    }
                }
            }
            None => {
                let mut at = 0.0;
                for word in &mut words {
                    let length = weight(word) / speed.max(0.25);
                    (word.start, word.end) = (at, at + length);
                    at += length
                        + if word.pause {
                            COMMA / speed.max(0.25)
                        } else {
                            0.0
                        };
                }
            }
        }
        words.retain(|word| !word.phones.is_empty());
        words
    }
}

/// When there was speech in a recording: the times of the words, without
/// the silence after them; or, without word times, where it was loud.
fn speech_spans(melody: &Melody) -> Vec<(f32, f32)> {
    const HOP: usize = 160;
    let levels: Vec<f32> = melody
        .audio
        .chunks(HOP)
        .map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt())
        .collect();
    let loudest = levels.iter().copied().fold(0.0, f32::max);
    // 30 dB below the loudest part.
    let floor = (loudest * 0.03).max(0.002);
    let loud = |frame: usize| levels.get(frame).is_some_and(|l| *l > floor);
    let frame = |t: f32| (t.max(0.0) * 100.0) as usize;
    if melody.words.is_empty() {
        let mut spans: Vec<(f32, f32)> = Vec::new();
        for i in (0..levels.len()).filter(|&i| loud(i)) {
            let t = i as f32 / 100.0;
            match spans.last_mut() {
                Some(span) if t - span.1 < 0.15 => span.1 = t + 0.01,
                _ => spans.push((t, t + 0.01)),
            }
        }
        return spans;
    }
    melody
        .words
        .iter()
        .map(|&(start, end)| {
            let frames = frame(start)..frame(end).max(frame(start) + 1);
            let first = frames.clone().find(|&f| loud(f));
            let last = frames.clone().rev().find(|&f| loud(f));
            match (first, last) {
                (Some(first), Some(last)) => {
                    let (from, to) = (first as f32 / 100.0, (last + 1) as f32 / 100.0);
                    (from, to.max(from + 0.08))
                }
                _ => (start, end),
            }
        })
        .collect()
}

/// Splits a word's time between its sounds.
fn share<T>(items: &[T], start: f32, end: f32, weight: impl Fn(&T) -> f32) -> Vec<(f32, f32)> {
    let total: f32 = items.iter().map(&weight).sum::<f32>().max(1e-6);
    let mut at = start;
    items
        .iter()
        .map(|item| {
            let length = weight(item) / total * (end - start);
            let span = (at, at + length);
            at += length;
            span
        })
        .collect()
}

/// The notes for words, in the way the bank is laid out.
fn notes(words: &[Word], style: Style) -> Vec<Note> {
    let mut notes = Vec::new();
    // What came last: “-” at the start or after a pause.
    let mut last = String::from("-");
    for (i, word) in words.iter().enumerate() {
        let gap_before = i == 0 || word.start - words[i - 1].end > REST || words[i - 1].pause;
        if gap_before && last != "-" {
            if !last.is_empty() {
                close(&mut notes, &last, style, words[i - 1].end);
            }
            last = "-".into();
        }
        match style {
            Style::Arpasing => {
                let spans = share(&word.phones, word.start, word.end, |p| {
                    if is_vowel(p) {
                        3.0
                    } else {
                        1.0
                    }
                });
                for (phone, (start, end)) in word.phones.iter().zip(spans) {
                    let mut aliases = vec![format!("{last} {phone}")];
                    if last != "-" {
                        aliases.push(phone.to_string());
                        aliases.push(format!("- {phone}"));
                    } else {
                        aliases.push(phone.to_string());
                    }
                    notes.push(Note {
                        aliases,
                        start,
                        end,
                        kind: Kind::Sound,
                    });
                    last = phone.to_string();
                }
            }
            Style::Japanese { kana, vcv, vc } => {
                let syllables = morae(&word.phones);
                let spans = share(&syllables, word.start, word.end, |m| {
                    if m.bare {
                        BARE_SHARE
                    } else if m.consonant.is_empty() {
                        1.0
                    } else {
                        1.3
                    }
                });
                for (n, (mora, (start, end))) in syllables.iter().zip(spans).enumerate() {
                    let spelled =
                        |(k, r): &(&str, &str)| if kana { k.to_string() } else { r.to_string() };
                    // After a consonant on its own, a syllable starts afresh.
                    let after_bare = last.is_empty();
                    let vowel_before = last != "-" && !after_bare;
                    if vc && !vcv && vowel_before && !mora.consonant.is_empty() && !mora.bare {
                        let short = &mora.consonant[..1];
                        notes.push(Note {
                            aliases: vec![
                                format!("{last} {}", mora.consonant),
                                format!("{last} {short}"),
                            ],
                            start,
                            end: start,
                            kind: Kind::Lead,
                        });
                    }
                    let mut aliases = Vec::new();
                    if vc && mora.bare && vowel_before && !mora.consonant.is_empty() {
                        // CVVC banks record “a s”: the consonant with no
                        // vowel after it.
                        aliases.push(format!("{last} {}", mora.consonant));
                        aliases.push(format!("{last} {}", &mora.consonant[..1]));
                    }
                    for spelling in &mora.spellings {
                        let name = spelled(spelling);
                        if vcv && vowel_before {
                            aliases.push(format!("{last} {name}"));
                        }
                        if after_bare {
                            aliases.push(name.clone());
                            aliases.push(format!("- {name}"));
                        } else {
                            if last == "-" {
                                aliases.push(format!("- {name}"));
                            }
                            aliases.push(name);
                        }
                    }
                    let end = if mora.bare {
                        // Cut the vowel Japanese would add: a breath of it
                        // carries the consonant, the rest goes. A word's
                        // last consonant can ring a little longer.
                        let keep = if n + 1 == syllables.len() {
                            BARE_LAST
                        } else {
                            BARE_VOWEL
                        };
                        end.min(start + keep)
                    } else {
                        end
                    };
                    notes.push(Note {
                        aliases,
                        start,
                        end,
                        kind: Kind::Sound,
                    });
                    last = if mora.bare {
                        String::new()
                    } else {
                        mora.vowel.to_string()
                    };
                }
            }
        }
    }
    if let Some(word) = words.last() {
        if last != "-" && !last.is_empty() {
            close(&mut notes, &last, style, word.end);
        }
    }
    notes
}

/// The end of a word before a pause: “a R”, “aa -”.
fn close(notes: &mut Vec<Note>, last: &str, style: Style, at: f32) {
    let aliases = match style {
        Style::Arpasing => vec![format!("{last} -")],
        Style::Japanese { .. } => vec![format!("{last} R"), format!("{last} -")],
    };
    notes.push(Note {
        aliases,
        start: at,
        end: at + 0.2,
        kind: Kind::Tail,
    });
}

/// The pitch to sing at, for every moment of the phrase.
fn melody_line(
    melody: Option<&Melody>,
    words: &[Word],
    natural: f32,
    settings: &UtauSettings,
) -> Box<dyn Fn(f32) -> f32 + Send> {
    let centre = natural * (settings.pitch / 12.0).exp2();
    let heard = melody.and_then(|melody| {
        let track = pitch::track(&melody.audio, 16_000, 160);
        let middle = pitch::median(&track)?;
        Some((pitch::smooth(&track)?, middle))
    });
    if let Some((track, middle)) = heard {
        let expression = settings.expression;
        return Box::new(move |t: f32| {
            let frame = ((t * 100.0).max(0.0) as usize).min(track.len() - 1);
            (centre.ln() + (track[frame].ln() - middle.ln()) * expression).exp()
        });
    }
    // Typed text: a little higher at first, falling, and up at questions.
    let sentences: Vec<(f32, f32, bool)> = {
        let mut out = Vec::new();
        let mut from = words.first().map_or(0.0, |w| w.start);
        for word in words {
            if word.pause {
                out.push((from, word.end, word.question));
                from = word.end;
            }
        }
        if let Some(word) = words.last() {
            if !word.pause {
                out.push((from, word.end, false));
            }
        }
        out
    };
    let expression = settings.expression;
    Box::new(move |t: f32| {
        let Some(&(from, to, question)) = sentences
            .iter()
            .find(|(_, to, _)| t <= *to)
            .or(sentences.last())
        else {
            return centre;
        };
        let along = ((t - from) / (to - from).max(0.1)).clamp(0.0, 1.0);
        let mut semitones = 2.0 - 3.0 * along;
        if question && to - t < 0.3 {
            semitones += 5.0 * (1.0 - (to - t) / 0.3);
        }
        centre * (semitones * expression / 12.0).exp2()
    })
}

impl VoiceBackend for UtauVoice {
    fn sample_rate(&self) -> u32 {
        RATE
    }

    fn capabilities(&self) -> VoiceCaps {
        VoiceCaps {
            cloning: false,
            speakers: 0,
        }
    }

    fn prepare(&mut self, params: &VoiceParams) -> Result<()> {
        let settings = params
            .voicebank
            .as_ref()
            .context("no voicebank was chosen")?;
        let loaded = self.bank(&settings.folder)?;
        if matches!(*loaded, Voicebank::DiffSinger(_)) && self.singer.is_none() {
            self.singer = Some(crate::diffsinger::host::RemoteSinger::start(
                &self.models_root,
            )?);
        }
        Ok(())
    }

    fn synthesize(&mut self, text: &str, params: &VoiceParams) -> Result<Vec<f32>> {
        let Some(settings) = params.voicebank.clone() else {
            bail!("no voicebank was chosen");
        };
        let loaded = self.bank(&settings.folder)?;
        let melody = params.melody.as_deref();
        let words = self.words(text, melody, params.speed);
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let mut sound = match &*loaded {
            Voicebank::Utau(loaded) => {
                let notes = notes(&words, loaded.style);
                let line = melody_line(melody, &words, loaded.natural, &settings);
                render::render(&loaded.bank, &notes, &*line)?.0
            }
            Voicebank::DiffSinger(ds) => {
                let line = melody_line(melody, &words, DIFFSINGER_PITCH, &settings);
                self.sing(ds, &words, &*line)?
            }
        };
        let peak = sound.iter().fold(0f32, |peak, s| peak.max(s.abs()));
        if peak > 0.0 {
            let gain = (0.7 / peak).min(4.0);
            sound.iter_mut().for_each(|s| *s *= gain);
        }
        Ok(sound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(phones: &[&'static str], start: f32, end: f32) -> Word {
        Word {
            phones: phones.to_vec(),
            start,
            end,
            pause: false,
            question: false,
        }
    }

    fn aliases(notes: &[Note]) -> Vec<&str> {
        notes.iter().map(|n| n.aliases[0].as_str()).collect()
    }

    #[test]
    fn notes_follow_the_bank() {
        let words = [
            word(&["hh", "ah", "l", "ow"], 0.0, 0.5),
            word(&["w", "er", "l", "d"], 0.55, 1.0),
        ];
        let english = notes(&words, Style::Arpasing);
        assert_eq!(
            aliases(&english),
            ["- hh", "hh ah", "ah l", "l ow", "ow w", "w er", "er l", "l d", "d -"]
        );
        let vcv = notes(
            &words,
            Style::Japanese {
                kana: true,
                vcv: true,
                vc: false,
            },
        );
        assert_eq!(
            aliases(&vcv),
            // “world” ends in consonants alone: る and ど, cut short, with
            // no vowel carried over.
            ["- は", "a ろ", "o わ", "a る", "ど"]
        );
        let cvvc = notes(
            &words,
            Style::Japanese {
                kana: false,
                vcv: false,
                vc: true,
            },
        );
        assert_eq!(
            aliases(&cvvc),
            ["- ha", "a r", "ro", "o w", "wa", "a r", "do"]
        );
        // A pause starts over.
        let apart = [word(&["hh", "ay"], 0.0, 0.3), word(&["hh", "ay"], 1.0, 1.3)];
        let cv = notes(
            &apart,
            Style::Japanese {
                kana: true,
                vcv: false,
                vc: false,
            },
        );
        assert_eq!(aliases(&cv), ["- は", "い", "i R", "- は", "い", "i R"]);
        assert!(english.windows(2).all(|w| w[0].start <= w[1].start));
    }

    /// Sings UTAU_TEXT with the bank in UTAU_BANK into UTAU_OUT, using the
    /// dictionary UTAU_LEXICON; UTAU_PITCH moves it.
    #[test]
    #[ignore = "needs a voicebank"]
    fn sings_with_a_real_bank() {
        let var = |name: &str| std::env::var(name).unwrap();
        let mut voice = UtauVoice::load(
            Path::new(&var("UTAU_LEXICON")).parent().unwrap(),
            Path::new(&var("UTAU_LEXICON")),
        )
        .unwrap();
        let settings = UtauSettings {
            folder: var("UTAU_BANK").into(),
            pitch: std::env::var("UTAU_PITCH")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(0.0),
            expression: 1.0,
        };
        let params = VoiceParams {
            voicebank: Some(Arc::new(settings)),
            ..VoiceParams::default()
        };
        let started = std::time::Instant::now();
        let sound = voice.synthesize(&var("UTAU_TEXT"), &params).unwrap();
        let loaded = voice.loaded.as_ref().unwrap().1.clone();
        let Voicebank::Utau(loaded) = &*loaded else {
            println!("sung in {:?}", started.elapsed());
            if let Ok(out) = std::env::var("UTAU_OUT") {
                crate::wav::write(Path::new(&out), &sound, RATE).unwrap();
            }
            return;
        };
        let words = voice.words(&var("UTAU_TEXT"), None, 1.0);
        let notes = notes(&words, loaded.style);
        let found: Vec<String> = notes
            .iter()
            .map(|n| {
                n.aliases
                    .iter()
                    .find(|a| loaded.bank.find(a, 60).is_some())
                    .cloned()
                    .unwrap_or(format!("?{}", n.aliases[0]))
            })
            .collect();
        println!(
            "{:?} {:.0} Hz, {} ms\n{}",
            loaded.style,
            loaded.natural,
            started.elapsed().as_millis(),
            found.join(" ")
        );
        crate::wav::write(Path::new(&var("UTAU_OUT")), &sound, RATE).unwrap();
    }

    /// Recognizes UTAU_SPEECH (16 kHz) with the models in UTAU_MODELS and
    /// sings it with UTAU_BANK into UTAU_OUT.
    #[test]
    #[ignore = "needs models and a voicebank"]
    fn sings_what_was_said() {
        let var = |name: &str| std::env::var(name).unwrap();
        let models = PathBuf::from(var("UTAU_MODELS"));
        let transcriber = crate::stt::Transcriber::load(&models, 2).unwrap();
        let speech = crate::wav::read(Path::new(&var("UTAU_SPEECH")))
            .unwrap()
            .samples;
        let (text, words) = transcriber.transcribe_timed(&speech);
        println!("{text}\n{words:?}");
        let mut voice =
            UtauVoice::load(&models, &models.join(crate::models::ENGLISH_LEXICON)).unwrap();
        let settings = UtauSettings {
            folder: var("UTAU_BANK").into(),
            pitch: std::env::var("UTAU_PITCH")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(0.0),
            expression: 1.0,
        };
        let params = VoiceParams {
            voicebank: Some(Arc::new(settings)),
            melody: Some(Arc::new(Melody {
                audio: speech,
                words,
            })),
            ..VoiceParams::default()
        };
        let sound = voice.synthesize(&text, &params).unwrap();
        crate::wav::write(Path::new(&var("UTAU_OUT")), &sound, RATE).unwrap();
    }

    #[test]
    fn voicebanks_are_installed_from_archives() {
        let dir = std::env::temp_dir().join(format!("transmogrify-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        bank::tests::bank(&dir.join("made"));
        // Zipped in a folder, with Shift-JIS names, a Mac's decomposed ば,
        // and an attempt to write outside.
        let archive = dir.join("bank.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        for name in [
            "oto.ini",
            "character.txt",
            "prefix.map",
            "あ.wav",
            "high/oto.ini",
        ] {
            let path = format!("テスト/{name}");
            zip.start_file(path.as_str(), options).unwrap();
            std::io::Write::write_all(
                &mut zip,
                &std::fs::read(dir.join("made").join(name)).unwrap(),
            )
            .unwrap();
        }
        zip.start_file("../evil.txt", options).unwrap();
        zip.start_file("テスト/は\u{3099}.wav", options).unwrap();
        zip.finish().unwrap();
        install(&archive, &dir.join("installed")).unwrap();
        let bank = Bank::open(&dir.join("installed")).unwrap();
        assert_eq!(bank.name.as_deref(), Some("テスト"));
        assert!(
            dir.join("installed/high/oto.ini").is_file() && dir.join("installed/ば.wav").is_file()
        );
        assert!(!dir.join("evil.txt").exists() && !dir.join("installed.partial").exists());
        assert_eq!(about(&archive).unwrap().name.as_deref(), Some("テスト"));
        assert_eq!(
            about(&dir.join("made")).unwrap().name.as_deref(),
            Some("テスト")
        );
        // From a folder; and something that is not a bank.
        assert!(install(&dir.join("made"), &dir.join("copied")).is_ok());
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        assert!(install(&dir.join("empty"), &dir.join("none")).is_err());
        assert!(!dir.join("none").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_voicebank_sings() {
        let dir = std::env::temp_dir().join(format!("transmogrify-sing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // One recording of a 200 Hz vowel serves as every syllable.
        let tone: Vec<f32> = (0..RATE)
            .map(|n| {
                let t = n as f32 / RATE as f32;
                (1..6)
                    .map(|k| (t * 200.0 * k as f32 * std::f32::consts::TAU).sin() / k as f32)
                    .sum::<f32>()
                    * 0.2
            })
            .collect();
        crate::wav::write(&dir.join("a.wav"), &tone, RATE).unwrap();
        let oto: String = [
            "- は", "は", "a ろ", "ろ", "o R", "- あ", "あ", "い", "う", "え", "お",
        ]
        .iter()
        .map(|alias| format!("a.wav={alias},50,40,-600,30,10\n"))
        .collect();
        std::fs::write(dir.join("oto.ini"), oto).unwrap();
        let lexicon = dir.join("lexicon.txt");
        std::fs::write(&lexicon, "hello || h ə lˈ o ʊ\n").unwrap();
        let mut voice = UtauVoice::load(lexicon.parent().unwrap(), &lexicon).unwrap();
        let mut params = VoiceParams {
            voicebank: Some(Arc::new(UtauSettings {
                folder: dir.clone(),
                pitch: 0.0,
                expression: 1.0,
            })),
            ..VoiceParams::default()
        };
        voice.prepare(&params).unwrap();
        let loaded = voice.loaded.as_ref().unwrap().1.clone();
        let Voicebank::Utau(loaded) = &*loaded else {
            panic!("not an UTAU bank")
        };
        assert!((loaded.natural - 200.0).abs() < 5.0, "{}", loaded.natural);
        // Typed: about as long as it takes to say.
        let sound = voice.synthesize("hello", &params).unwrap();
        let seconds = sound.len() as f32 / RATE as f32;
        assert!((0.3..1.2).contains(&seconds), "{seconds}");
        // Heard: at the speaker's pitch, moved up an octave.
        let speech: Vec<f32> = (0..16_000)
            .map(|n| (n as f32 * 120.0 * std::f32::consts::TAU / 16_000.0).sin() * 0.3)
            .collect();
        params.melody = Some(Arc::new(Melody {
            audio: speech,
            words: vec![(0.1, 0.9)],
        }));
        params.voicebank = Some(Arc::new(UtauSettings {
            folder: dir.clone(),
            pitch: 12.0,
            expression: 1.0,
        }));
        let sound = voice.synthesize("hello", &params).unwrap();
        let small: Vec<f32> = sound.iter().step_by(2).copied().collect();
        let found = pitch::median(&pitch::track(&small, RATE / 2, 220)).unwrap();
        assert!((found - 400.0).abs() < 20.0, "{found}");
        let seconds = sound.len() as f32 / RATE as f32;
        assert!((0.75..1.3).contains(&seconds), "{seconds}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod intelligibility {
    use super::*;

    const SENTENCES: &[&str] = &[
        "Hello everyone, welcome to the stream.",
        "How are you doing today?",
        "I think we should go left at the next door.",
        "Can you hear me now?",
        "That was a really good game, thanks for playing.",
        "Please pass me the water bottle.",
        "My favorite color is green.",
        "We need three more players before we start.",
        "Turn the music down a little bit.",
        "Where did you put my keys?",
        "This is the best pizza in town.",
        "Let me know when you are ready.",
        "The train leaves at seven tomorrow morning.",
        "Watch out for the dog behind the fence.",
        "I just finished reading that book.",
        "Could you send me the file again?",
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

    /// Word error rate: edits needed to turn `got` into `want`, per word.
    fn wer(want: &[String], got: &[String]) -> f32 {
        let mut row: Vec<usize> = (0..=got.len()).collect();
        for (i, w) in want.iter().enumerate() {
            let mut prev = row[0];
            row[0] = i + 1;
            for (j, g) in got.iter().enumerate() {
                let cost = usize::from(w != g);
                let next = (row[j + 1] + 1).min(row[j] + 1).min(prev + cost);
                prev = row[j + 1];
                row[j + 1] = next;
            }
        }
        row[got.len()] as f32 / want.len().max(1) as f32
    }

    /// How much of what a voicebank says the speech recognition gets back.
    /// `UTAU_MODELS`, and `UTAU_BANKS` as folders separated by `:`.
    #[test]
    #[ignore]
    fn recognised_words() {
        let models = PathBuf::from(std::env::var("UTAU_MODELS").unwrap());
        let transcriber = crate::stt::Transcriber::load(&models, 2).unwrap();
        let mut voice =
            UtauVoice::load(&models, &models.join(crate::models::ENGLISH_LEXICON)).unwrap();
        for bank in std::env::var("UTAU_BANKS").unwrap().split(':') {
            let params = VoiceParams {
                voicebank: Some(Arc::new(UtauSettings {
                    folder: bank.into(),
                    pitch: 0.0,
                    expression: 1.0,
                })),
                ..VoiceParams::default()
            };
            let mut total = 0.0;
            for sentence in SENTENCES {
                let sound = voice.synthesize(sentence, &params).unwrap();
                let sound = bank::resample(&sound, RATE, 16_000);
                let heard = transcriber.transcribe(&sound);
                let error = wer(&words(sentence), &words(&heard));
                total += error;
                println!("  {:>4.0}%  {sentence} -> {heard}", error * 100.0);
            }
            println!(
                "{}: {:.0}% of words wrong\n",
                Path::new(bank).file_name().unwrap().to_string_lossy(),
                total / SENTENCES.len() as f32 * 100.0
            );
        }
    }
}
