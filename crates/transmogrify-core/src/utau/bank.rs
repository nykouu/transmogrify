//! A UTAU voicebank: recordings of syllables, and `oto.ini` files that say
//! where in them each sound is.
//!
//! Older banks are written in Shift-JIS, newer ones in UTF-8. Banks may have
//! several pitches or voice styles, told apart by text before or after each
//! alias: `prefix.map` (UTAU) or the subbanks of `character.yaml` (OpenUtau).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context as _, Result};

/// Folders below the bank's own that may hold `oto.ini` files.
const MAX_DEPTH: usize = 3;
/// Sample rate everything is turned into.
pub const RATE: u32 = 44_100;
/// Recordings kept in memory; a phrase uses a few dozen.
const CACHED: usize = 256;

/// Where a sound is in a recording, in milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub file: PathBuf,
    /// Start of the sound.
    pub offset: f32,
    /// Part after the start that is never stretched.
    pub consonant: f32,
    /// End: from the end of the file if positive, from the start of the
    /// sound if negative.
    pub cutoff: f32,
    /// Where the note begins, after the start.
    pub preutterance: f32,
    /// How long it is blended with the sound before.
    pub overlap: f32,
}

/// Text around an alias for a range of notes.
#[derive(Debug, Clone, PartialEq)]
struct Variant {
    prefix: String,
    suffix: String,
    /// MIDI notes, inclusive.
    notes: (u8, u8),
}

/// Joins kana and a separate voicing mark (ば written as は + ゛), as Macs
/// store file names, into one character, as everything else writes them.
pub fn compose(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let mark = match c {
            '\u{3099}' => 1,
            '\u{309A}' => 2,
            _ => {
                out.push(c);
                continue;
            }
        };
        let Some(last) = out.pop() else {
            out.push(c);
            continue;
        };
        let joined = match (last, mark) {
            ('う', 1) => Some('ゔ'),
            ('ウ', 1) => Some('ヴ'),
            ('ワ', 1) => Some('ヷ'),
            ('ヲ', 1) => Some('ヺ'),
            ('ゝ', 1) => Some('ゞ'),
            ('ヽ', 1) => Some('ヾ'),
            _ => {
                let code = last as u32;
                let kana = (0x304B..=0x307D).contains(&code) || (0x30AB..=0x30DD).contains(&code);
                // か→が and は→ぱ: the voiced forms follow their letter.
                let row_h = matches!(code % 0x60, 0x2F | 0x32 | 0x35 | 0x38 | 0x3B) || {
                    let base = if code >= 0x30A0 { code - 0x60 } else { code };
                    matches!(base, 0x306F | 0x3072 | 0x3075 | 0x3078 | 0x307B)
                };
                let allowed = kana && (mark == 1 || row_h);
                allowed.then(|| char::from_u32(code + mark)).flatten()
            }
        };
        match joined {
            Some(joined) => out.push(joined),
            None => {
                out.push(last);
                out.push(c);
            }
        }
    }
    out
}

/// Text in the bank's own encoding.
pub fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned(),
    }
}

/// `C4` → 60, `A#3` → 58.
fn note(name: &str) -> Option<u8> {
    let name = name.trim();
    let split = name.find(|c: char| c.is_ascii_digit() || c == '-')?;
    let (pitch, octave) = name.split_at(split);
    let step = match pitch {
        "C" => 0,
        "C#" | "Db" => 1,
        "D" => 2,
        "D#" | "Eb" => 3,
        "E" => 4,
        "F" => 5,
        "F#" | "Gb" => 6,
        "G" => 7,
        "G#" | "Ab" => 8,
        "A" => 9,
        "A#" | "Bb" => 10,
        "B" => 11,
        _ => return None,
    };
    let octave: i32 = octave.parse().ok()?;
    u8::try_from((octave + 1) * 12 + step).ok()
}

/// The MIDI note nearest to a pitch in Hz.
pub fn midi(hz: f32) -> u8 {
    (69.0 + 12.0 * (hz.max(8.0) / 440.0).log2())
        .round()
        .clamp(0.0, 127.0) as u8
}

/// The name and picture of a bank, and its variants.
#[derive(Debug, Default)]
struct Character {
    name: Option<String>,
    image: Option<String>,
    variants: Vec<Variant>,
}

/// The name and the picture's file name from a bank's `character.txt` and
/// `character.yaml`.
pub fn describe(txt: Option<&[u8]>, yaml: Option<&[u8]>) -> (Option<String>, Option<String>) {
    let mut character = Character::default();
    if let Some(bytes) = txt {
        read_character_txt(&decode(bytes), &mut character);
    }
    if let Some(bytes) = yaml {
        read_character_yaml(&decode(bytes), &mut character);
    }
    (character.name, character.image)
}

/// `character.txt`: `name=…`, `image=…`.
fn read_character_txt(text: &str, character: &mut Character) {
    for line in text.lines() {
        let Some((key, value)) = line.split_once(['=', '：']) else {
            continue;
        };
        let value = value.trim().to_string();
        match key.trim().to_lowercase().as_str() {
            "name" if !value.is_empty() => character.name = Some(value),
            "image" if !value.is_empty() => character.image = Some(value),
            _ => {}
        }
    }
}

/// The few parts of OpenUtau's `character.yaml` that matter here. Subbanks
/// with a colour are voice styles; those without are the normal voice.
fn read_character_yaml(text: &str, character: &mut Character) {
    let value = |line: &str| {
        let value = line.split_once(':').map_or("", |(_, v)| v).trim();
        value.trim_matches(['"', '\'']).to_string()
    };
    #[derive(Default)]
    struct Subbank {
        color: String,
        prefix: String,
        suffix: String,
        ranges: Vec<(u8, u8)>,
    }
    let mut subbanks: Vec<Subbank> = Vec::new();
    let mut in_subbanks = false;
    let mut in_ranges = false;
    // How far the subbanks' “- ” is indented; ranges are further in.
    let mut item_indent = 0;
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if indent == 0 && !line.starts_with('-') {
            in_subbanks = line.starts_with("subbanks:");
            in_ranges = false;
            if line.starts_with("name:") {
                character.name = Some(value(line)).filter(|v| !v.is_empty());
            } else if line.starts_with("image:") {
                character.image = Some(value(line)).filter(|v| !v.is_empty());
            }
            continue;
        }
        if !in_subbanks {
            continue;
        }
        let (item, field) = match line.strip_prefix('-') {
            Some(rest) => (true, rest.trim()),
            None => (false, line),
        };
        if item && in_ranges && indent > item_indent {
            let range = field.trim_matches(['"', '\'']);
            let (low, high) = range.split_once('-').unwrap_or((range, range));
            if let (Some(low), Some(high), Some(bank)) =
                (note(low), note(high), subbanks.last_mut())
            {
                bank.ranges.push((low, high));
            }
            continue;
        }
        if item {
            subbanks.push(Subbank::default());
            item_indent = indent;
        }
        in_ranges = false;
        let Some(bank) = subbanks.last_mut() else {
            continue;
        };
        if field.starts_with("color:") {
            bank.color = value(field);
        } else if field.starts_with("prefix:") {
            bank.prefix = value(field);
        } else if field.starts_with("suffix:") {
            bank.suffix = value(field);
        } else if field.starts_with("tone_ranges:") {
            in_ranges = true;
        }
    }
    // The normal voice; failing that, the first style.
    let plain = subbanks.iter().any(|bank| bank.color.is_empty());
    let first = subbanks
        .first()
        .map(|bank| bank.color.clone())
        .unwrap_or_default();
    for bank in subbanks {
        if (plain && !bank.color.is_empty()) || (!plain && bank.color != first) {
            continue;
        }
        for notes in &bank.ranges {
            character.variants.push(Variant {
                prefix: bank.prefix.clone(),
                suffix: bank.suffix.clone(),
                notes: *notes,
            });
        }
    }
}

/// `prefix.map`: a note, then a prefix and a suffix, separated by tabs.
fn read_prefix_map(text: &str) -> Vec<Variant> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let notes = note(parts.next()?)?;
            let prefix = parts.next().unwrap_or("").to_string();
            let suffix = parts.next().unwrap_or("").trim_end().to_string();
            Some(Variant {
                prefix,
                suffix,
                notes: (notes, notes),
            })
        })
        .collect()
}

/// A recording, at [`RATE`].
pub type Samples = Arc<Vec<f32>>;

pub struct Bank {
    pub folder: PathBuf,
    pub name: Option<String>,
    /// A picture of the character, if the bank has one.
    pub image: Option<PathBuf>,
    entries: HashMap<String, Entry>,
    variants: Vec<Variant>,
    recordings: Mutex<Vec<(PathBuf, Samples)>>,
}

impl Bank {
    pub fn open(folder: &Path) -> Result<Self> {
        let mut character = Character::default();
        if let Ok(bytes) = std::fs::read(folder.join("character.txt")) {
            read_character_txt(&decode(&bytes), &mut character);
        }
        if let Ok(bytes) = std::fs::read(folder.join("character.yaml")) {
            read_character_yaml(&decode(&bytes), &mut character);
        }
        if let Ok(bytes) = std::fs::read(folder.join("prefix.map")) {
            let mapped = read_prefix_map(&decode(&bytes));
            if mapped
                .iter()
                .any(|v| !v.prefix.is_empty() || !v.suffix.is_empty())
            {
                character.variants = mapped;
            }
        }
        let mut entries = HashMap::new();
        let mut otos = Vec::new();
        find_otos(folder, 0, &mut otos);
        // Upper folders first: theirs are the plain aliases.
        otos.sort_by_key(|path| path.components().count());
        for oto in otos {
            let text = decode(&std::fs::read(&oto)?);
            let dir = oto.parent().unwrap_or(folder);
            let names = listing(dir);
            for (alias, mut entry) in parse_oto(&text, dir) {
                if !entry.file.exists() {
                    let name = entry
                        .file
                        .file_name()
                        .map(|n| compose(&n.to_string_lossy()));
                    if let Some(found) =
                        name.and_then(|name| names.iter().find(|(n, _)| *n == name))
                    {
                        entry.file = found.1.clone();
                    }
                }
                entries.entry(alias).or_insert(entry);
            }
        }
        if entries.is_empty() {
            bail!("there is no oto.ini in this folder, so it is not a UTAU voicebank");
        }
        let image = character
            .image
            .map(|image| folder.join(image.replace('\\', "/")))
            .filter(|path| path.is_file());
        Ok(Self {
            folder: folder.to_path_buf(),
            name: character.name,
            image,
            entries,
            variants: character.variants,
            recordings: Mutex::new(Vec::new()),
        })
    }

    /// Whether the bank has this alias in any variant.
    pub fn has(&self, alias: &str) -> bool {
        self.entries.contains_key(alias)
            || self.variants.iter().any(|v| {
                self.entries
                    .contains_key(&format!("{}{alias}{}", v.prefix, v.suffix))
            })
    }

    /// The entry for an alias, in the variant made for `note`.
    pub fn find(&self, alias: &str, note: u8) -> Option<&Entry> {
        let mut variants: Vec<&Variant> = self.variants.iter().collect();
        // Those for this note first, then the nearest.
        variants.sort_by_key(|v| {
            let (low, high) = v.notes;
            if note < low {
                low - note
            } else {
                note.saturating_sub(high)
            }
        });
        variants
            .iter()
            .map(|v| format!("{}{alias}{}", v.prefix, v.suffix))
            .chain([alias.to_string()])
            .find_map(|name| self.entries.get(&name))
    }

    /// All aliases, for telling what kind of bank this is.
    pub fn aliases(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// A recording, mono at [`RATE`].
    pub fn recording(&self, file: &Path) -> Result<Samples> {
        let mut cache = self.recordings.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, samples)) = cache.iter().find(|(path, _)| path == file) {
            return Ok(samples.clone());
        }
        let audio =
            crate::wav::read(file).with_context(|| format!("cannot read {}", file.display()))?;
        let samples = Arc::new(resample(&audio.samples, audio.sample_rate, RATE));
        if cache.len() >= CACHED {
            cache.remove(0);
        }
        cache.push((file.to_path_buf(), samples.clone()));
        Ok(samples)
    }
}

/// Changes the sample rate; recordings are clean, so straight lines between
/// the samples are enough.
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || from == 0 {
        return samples.to_vec();
    }
    let step = f64::from(from) / f64::from(to);
    let count = (samples.len() as f64 / step) as usize;
    (0..count)
        .map(|n| {
            let at = n as f64 * step;
            let i = at as usize;
            let frac = (at - i as f64) as f32;
            let next = samples.get(i + 1).copied().unwrap_or(samples[i]);
            samples[i] + (next - samples[i]) * frac
        })
        .collect()
}

/// The files in a folder, by their names written the usual way.
fn listing(dir: &Path) -> Vec<(String, PathBuf)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| (compose(&item.file_name().to_string_lossy()), item.path()))
        .collect()
}

fn find_otos(folder: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(items) = std::fs::read_dir(folder) else {
        return;
    };
    for item in items.flatten() {
        let path = item.path();
        if path.is_dir() && depth < MAX_DEPTH {
            find_otos(&path, depth + 1, found);
        } else if item
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case("oto.ini")
        {
            found.push(path);
        }
    }
}

/// `file.wav=alias,offset,consonant,cutoff,preutterance,overlap`
fn parse_oto(text: &str, dir: &Path) -> Vec<(String, Entry)> {
    text.lines()
        .filter_map(|line| {
            let (file, rest) = line.trim().split_once('=')?;
            let mut fields = rest.split(',');
            let mut alias = fields.next()?.trim().to_string();
            let mut number = || {
                fields
                    .next()
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .unwrap_or(0.0)
            };
            let entry = Entry {
                file: dir.join(file.replace('\\', "/")),
                offset: number().max(0.0),
                consonant: number().max(0.0),
                cutoff: number(),
                preutterance: number().max(0.0),
                overlap: number(),
            };
            if alias.is_empty() {
                // An alias of its own is not needed: the file's name will do.
                alias = Path::new(file).file_stem()?.to_string_lossy().into_owned();
            }
            Some((alias, entry))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A bank with two pitches, written in Shift-JIS like old ones.
    pub(crate) fn bank(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir.join("high")).unwrap();
        let (character, _, _) = encoding_rs::SHIFT_JIS.encode("name=テスト\nimage=icon.bmp\n");
        std::fs::write(dir.join("character.txt"), character).unwrap();
        let oto = "あ.wav=- あ,100,50,-400,40,10\nあ.wav=あ,120,30,-380,20,10\nか.wav=,80,60,-300,70,20\n";
        std::fs::write(dir.join("oto.ini"), encoding_rs::SHIFT_JIS.encode(oto).0).unwrap();
        let high = "あ.wav=- あH,100,50,-400,40,10\n";
        std::fs::write(
            dir.join("high/oto.ini"),
            encoding_rs::SHIFT_JIS.encode(high).0,
        )
        .unwrap();
        std::fs::write(dir.join("prefix.map"), "C5\t\tH\nC4\t\t\n").unwrap();
        let tone: Vec<f32> = (0..22_050)
            .map(|n| (n as f32 * 220.0 * std::f32::consts::TAU / 22_050.0).sin() * 0.5)
            .collect();
        crate::wav::write(&dir.join("あ.wav"), &tone, 22_050).unwrap();
    }

    #[test]
    fn banks_are_read() {
        let dir = std::env::temp_dir().join(format!("transmogrify-bank-{}", std::process::id()));
        bank(&dir);
        let bank = Bank::open(&dir).unwrap();
        assert_eq!(bank.name.as_deref(), Some("テスト"));
        assert!(bank.has("あ") && bank.has("- あ") && bank.has("か") && !bank.has("さ"));
        assert_eq!(bank.find("- あ", 72).unwrap().file, dir.join("high/あ.wav"));
        assert_eq!(bank.find("- あ", 60).unwrap().file, dir.join("あ.wav"));
        let entry = bank.find("か", 60).unwrap();
        assert_eq!(
            (entry.offset, entry.preutterance, entry.overlap),
            (80.0, 70.0, 20.0)
        );
        let samples = bank.recording(&dir.join("あ.wav")).unwrap();
        assert_eq!(samples.len(), 44_100);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn subbanks_of_character_yaml() {
        let text = "text_file_encoding: utf-8\nimage: icon.png\nsubbanks:\n- color: \"\"\n  prefix: \"\"\n  suffix: _F\n  tone_ranges:\n  - B4-B7\n- color: \"\"\n  prefix: \"\"\n    suffix: _O\n    tone_ranges:\n      - C1-A#4\n- color: Soft\n  prefix: \"\"\n  suffix: _S\n  tone_ranges:\n  - C1-B7\n";
        let mut character = Character::default();
        read_character_yaml(text, &mut character);
        assert_eq!(character.image.as_deref(), Some("icon.png"));
        let found: Vec<_> = character
            .variants
            .iter()
            .map(|v| (v.suffix.as_str(), v.notes))
            .collect();
        assert_eq!(found, [("_F", (71, 107)), ("_O", (24, 70))]);
        assert_eq!((note("A#4"), note("C-1")), (Some(70), Some(0)));
        assert_eq!(midi(261.6), 60);
        assert_eq!(
            compose("_は\u{3099}_ふ\u{309A}_か\u{3099}_ウ\u{3099}_あ\u{3099}"),
            "_ば_ぷ_が_ヴ_あ\u{3099}"
        );
    }
}
