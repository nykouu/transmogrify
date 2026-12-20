//! Rewrites text into words a pronunciation dictionary knows.
//!
//! ZipVoice looks every word up in a dictionary and silently skips the ones
//! it does not find. Names, made-up words and numbers would go missing, so
//! they are respelled first: "VRChat" becomes "v r chat", "Kaylee" becomes
//! "kay lee", "42" becomes "forty two".

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// Words missing from the downloaded dictionary, which lacks even "or" and
/// "her". Made with espeak-ng, like the dictionary itself.
pub const EXTRA_LEXICON: &str = include_str!("../data/lexicon-extra.txt");

/// More missing words, with Wiktionary's American pronunciations rewritten
/// in the dictionary's sounds (`scripts/wiktionary-lexicon.py`).
/// CC BY-SA 4.0; see `THIRD_PARTY_NOTICES.md`.
pub const WIKTIONARY_LEXICON: &str = include_str!("../data/lexicon-wiktionary.txt");

/// The lines added to the downloaded dictionary. Neither file repeats a
/// word of the other or of the dictionary.
pub fn added_lines<'a>() -> std::iter::Chain<std::str::Lines<'a>, std::str::Lines<'a>> {
    WIKTIONARY_LEXICON.lines().chain(EXTRA_LEXICON.lines())
}

/// Stands for the space between words in the generated files, whose format
/// cannot express a plain space.
const WORD_BOUNDARY: &str = "▁";
/// Raise this when the generated files change.
const GENERATED: &str = "zipvoice-en-2";

/// Files for ZipVoice, generated from the downloaded ones.
pub struct PronunciationFiles {
    pub lexicon: PathBuf,
    pub tokens: PathBuf,
}

/// Writes a dictionary that works with ZipVoice into the models folder,
/// unless it is there already.
///
/// The model learned to speak from text with spaces, but the engine joins
/// the sounds of neighbouring words without any, which slurs them together
/// ("beat everyone" becomes "beat teveryone"). So every entry here starts
/// with the space itself. The missing words are added as well.
pub fn pronunciation_files(
    models_root: &Path,
    lexicon: &Path,
    tokens: &Path,
) -> Result<PronunciationFiles> {
    let files = PronunciationFiles {
        lexicon: models_root.join(format!("{GENERATED}-lexicon.txt")),
        tokens: models_root.join(format!("{GENERATED}-tokens.txt")),
    };
    if !files.tokens.exists() {
        write(&files.tokens, &add_boundary_token(&read(tokens)?)?)?;
    }
    if !files.lexicon.exists() {
        let lines: String = read(lexicon)?
            .lines()
            .chain(added_lines())
            .filter_map(with_boundaries)
            .collect();
        write(&files.lexicon, &lines)?;
    }
    Ok(files)
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
}

/// Writes beside the destination and renames, so a file is never half done.
fn write(path: &Path, text: &str) -> Result<()> {
    let partial = path.with_extension("partial");
    std::fs::write(&partial, text)
        .and_then(|()| std::fs::rename(&partial, path))
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Gives the space token a second name that can be used in a dictionary.
fn add_boundary_token(tokens: &str) -> Result<String> {
    let id = tokens
        .lines()
        .find_map(|line| line.strip_prefix(" \t"))
        .context("the voice model has no space token")?;
    Ok(format!(
        "{}\n{WORD_BOUNDARY}\t{id}\n",
        tokens.trim_end_matches('\n')
    ))
}

/// `in a row || ˌ ɪ n ɐ   ɹˈ o ʊ` → `in a row || ▁ ˌ ɪ n ɐ ▁ ɹˈ o ʊ`.
/// Comments give `None`.
fn with_boundaries(line: &str) -> Option<String> {
    let (word, phones) = line.split_once("||")?;
    if word.starts_with('#') {
        return None;
    }
    // Wider gaps separate the words of an entry.
    let words: Vec<&str> = phones
        .split("  ")
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect();
    let boundary = format!(" {WORD_BOUNDARY} ");
    (!words.is_empty()).then(|| format!("{} ||{boundary}{}\n", word.trim(), words.join(&boundary)))
}

/// The words in a pronunciation dictionary.
#[derive(Debug, Default)]
pub struct Dictionary {
    /// Each word with the number of sounds in it.
    words: HashMap<String, usize>,
}

impl Dictionary {
    /// Reads the words of a sherpa-onnx lexicon file (`word || phones`).
    /// Entries for several words are skipped.
    pub fn read(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let words = text
            .lines()
            .filter_map(|line| line.split_once("||"))
            .map(|(word, phones)| (word.trim(), phones))
            .filter(|(word, _)| !word.is_empty() && !word.contains(' '))
            .map(|(word, phones)| {
                let sounds = phones.chars().filter(|c| !c.is_whitespace()).count();
                (word.to_lowercase(), sounds)
            })
            .collect();
        Ok(Self { words })
    }

    /// Number of sounds, pauses included, in text made of known words.
    pub fn sounds(&self, text: &str) -> usize {
        text.split_whitespace()
            .map(|token| {
                let word = token.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
                let mark = usize::from(token.ends_with(['.', ',', '!', '?', ';', ':']));
                self.words.get(&word.to_lowercase()).copied().unwrap_or(4) + mark
            })
            .sum()
    }

    /// Respells `text` so that every word can be pronounced.
    pub fn respell(&self, text: &str) -> String {
        let text = text.replace(['’', '‘'], "'");
        let mut out: Vec<String> = Vec::new();
        for token in text.split_whitespace() {
            // Hyphens and dashes join words; say the parts.
            for part in token.split(['-', '–', '—', '/', '_']) {
                let start = part.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '$');
                let core = start.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '%');
                if core.is_empty() {
                    continue;
                }
                let tail: String = start[core.len()..]
                    .chars()
                    .filter(|c| matches!(c, '.' | ',' | '!' | '?' | ';' | ':'))
                    .take(1)
                    .collect();
                out.push(format!("{}{tail}", self.word(core)));
            }
        }
        out.join(" ")
    }

    fn word(&self, word: &str) -> String {
        if word.chars().any(|c| c.is_ascii_digit()) {
            return self.with_digits(word);
        }
        let lower = word.to_lowercase();
        let unit = match lower.as_str() {
            "ghz" => "gigahertz",
            "mhz" => "megahertz",
            "gb" => "gigabytes",
            "mb" => "megabytes",
            "tb" => "terabytes",
            "km" => "kilometers",
            "kg" => "kilograms",
            "cm" => "centimeters",
            "mm" => "millimeters",
            "mph" => "miles per hour",
            _ => "",
        };
        if !unit.is_empty() {
            return unit.to_string();
        }
        if self.words.contains_key(&lower) {
            return word.to_string();
        }
        for ending in ["'s", "'"] {
            if let Some(stem) = lower.strip_suffix(ending) {
                if !stem.is_empty() {
                    return format!("{}s", self.word(&word[..stem.len()]));
                }
            }
        }
        // Parts of CamelCase and runs of capitals.
        let parts = split_case(word);
        if parts.len() > 1 {
            return parts
                .iter()
                .map(|part| self.word(part))
                .collect::<Vec<_>>()
                .join(" ");
        }
        // Capitals alone are an abbreviation.
        if lower.chars().count() <= 5 && word.chars().all(char::is_uppercase) {
            return spell(&lower);
        }
        self.split_known(&lower).unwrap_or_else(|| spell(&lower))
    }

    /// Splits an unknown word into the fewest known ones ("kay lee"),
    /// preferring even pieces over a long one and a stub.
    fn split_known(&self, word: &str) -> Option<String> {
        let chars: Vec<char> = word.chars().filter(|c| c.is_alphabetic()).collect();
        let n = chars.len();
        // best[i]: cost and previous split for the first i letters.
        let mut best: Vec<Option<(usize, usize)>> = vec![None; n + 1];
        best[0] = Some((0, 0));
        for end in 1..=n {
            for start in 0..end {
                let Some((cost, _)) = best[start] else {
                    continue;
                };
                let piece: String = chars[start..end].iter().collect();
                let length = end - start;
                if !self.words.contains_key(&piece) {
                    continue;
                }
                let cost = cost + 10 + [0, 30, 6, 1][length.min(3)];
                if best[end].is_none_or(|(other, _)| cost < other) {
                    best[end] = Some((cost, start));
                }
            }
        }
        let mut pieces = Vec::new();
        let mut end = n;
        while end > 0 {
            let (_, start) = best[end]?;
            pieces.push(chars[start..end].iter().collect::<String>());
            end = start;
        }
        pieces.reverse();
        (!pieces.is_empty()).then(|| pieces.join(" "))
    }

    fn with_digits(&self, word: &str) -> String {
        let (money, word) = match word.strip_prefix('$') {
            Some(rest) => (true, rest),
            None => (false, word),
        };
        let (percent, word) = match word.strip_suffix('%') {
            Some(rest) => (true, rest),
            None => (false, word),
        };
        // "3:30" and "2.0" keep their parts; "1,000" is one number.
        let grouped = word.contains(',');
        let word = word.replace(',', "");
        let mut out: Vec<String> = Vec::new();
        let mut rest = word.as_str();
        let mut after_point = false;
        while let Some(first) = rest.chars().next() {
            let digit = first.is_ascii_digit();
            let end = rest
                .find(|c: char| c.is_ascii_digit() != digit)
                .unwrap_or(rest.len());
            let (run, tail) = rest.split_at(end);
            rest = tail;
            if !digit {
                after_point = run == "." && !rest.is_empty();
                if after_point {
                    out.push("point".into());
                } else {
                    let letters = run.trim_matches(|c: char| !c.is_alphabetic());
                    if !letters.is_empty() {
                        out.push(self.word(letters));
                    }
                }
                continue;
            }
            let ordinal = ["st", "nd", "rd", "th"]
                .iter()
                .find(|ending| rest.eq_ignore_ascii_case(ending));
            match run.parse::<u64>() {
                Ok(value) if ordinal.is_some() => {
                    out.push(ordinal_words(value));
                    rest = "";
                }
                Ok(value) if !after_point && (run == "0" || !run.starts_with('0')) => {
                    out.push(if run.len() == 4 && !money && !percent && !grouped {
                        year_words(value)
                    } else {
                        number_words(value)
                    })
                }
                // Decimals, codes and endless numbers: digit by digit.
                _ => out.extend(
                    run.chars()
                        .filter_map(|c| c.to_digit(10))
                        .map(|d| ONES[d as usize].to_string()),
                ),
            }
            after_point = false;
        }
        if money {
            out.push(if word == "1" { "dollar" } else { "dollars" }.into());
        }
        if percent {
            out.push("percent".into());
        }
        out.join(" ")
    }
}

/// "VRChat" → "VR", "Chat"; "HotDog" → "Hot", "Dog".
fn split_case(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut parts = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        let boundary = i > 0
            && c.is_uppercase()
            && (chars[i - 1].is_lowercase()
                || chars.get(i + 1).is_some_and(|next| next.is_lowercase()));
        if boundary {
            parts.push(String::new());
        }
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts
}

fn spell(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphabetic())
        .map(String::from)
        .collect::<Vec<_>>()
        .join(" ")
}

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

fn number_words(n: u64) -> String {
    let join = |head: String, rest: u64| {
        if rest == 0 {
            head
        } else {
            format!("{head} {}", number_words(rest))
        }
    };
    match n {
        0..=19 => ONES[n as usize].into(),
        20..=99 => join(TENS[(n / 10) as usize].into(), n % 10),
        100..=999 => join(format!("{} hundred", ONES[(n / 100) as usize]), n % 100),
        1_000..=999_999 => join(format!("{} thousand", number_words(n / 1_000)), n % 1_000),
        1_000_000..=999_999_999 => join(
            format!("{} million", number_words(n / 1_000_000)),
            n % 1_000_000,
        ),
        _ => join(
            format!("{} billion", number_words(n / 1_000_000_000)),
            n % 1_000_000_000,
        ),
    }
}

/// Four digits are usually a year: "2026" → "twenty twenty six".
fn year_words(n: u64) -> String {
    match (n / 100, n % 100) {
        (_, 0) | (20, 1..=9) => number_words(n),
        (head, rest @ 1..=9) => format!("{} oh {}", number_words(head), number_words(rest)),
        (head, rest) => format!("{} {}", number_words(head), number_words(rest)),
    }
}

fn ordinal_words(n: u64) -> String {
    let words = number_words(n);
    let (head, last) = match words.rsplit_once(' ') {
        Some((head, last)) => (format!("{head} "), last.to_string()),
        None => (String::new(), words),
    };
    let last = match last.as_str() {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        other => match other.strip_suffix('y') {
            Some(stem) => format!("{stem}ieth"),
            None => format!("{other}th"),
        },
    };
    head + &last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary() -> Dictionary {
        Dictionary {
            words:
                "i was in with chat kay lee key board hot dog the it's don't bob bobs v r a b c d e"
                    .split(' ')
                    .map(|word| (word.to_string(), word.len()))
                    .collect(),
        }
    }

    #[test]
    fn unknown_words_are_respelled_not_dropped() {
        let d = dictionary();
        assert_eq!(
            d.respell("I was in VRChat with Kaylee!"),
            "I was in v r Chat with kay lee!"
        );
        assert_eq!(d.respell("the hot-dog, HotDog"), "the hot dog, Hot Dog");
        assert_eq!(d.respell("Bob's"), "Bobs");
        assert_eq!(d.respell("xqz"), "x q z");
        assert_eq!(d.respell("It’s … don’t"), "It's don't");
        assert_eq!(d.respell(""), "");
    }

    #[test]
    fn sounds_are_counted() {
        let d = dictionary();
        assert_eq!(d.sounds("The hot dog, it's"), 3 + 3 + 4 + 4);
        assert_eq!(d.sounds(""), 0);
    }

    #[test]
    fn words_are_kept_apart() {
        assert_eq!(
            with_boundaries("in a row || ˌ ɪ n ɐ   ɹˈ o ʊ").as_deref(),
            Some("in a row || ▁ ˌ ɪ n ɐ ▁ ɹˈ o ʊ\n")
        );
        assert_eq!(with_boundaries("# made by || hand"), None);
        assert_eq!(with_boundaries("nothing"), None);
        assert_eq!(
            add_boundary_token("_\t0\n \t3\na\t13\n").unwrap(),
            "_\t0\n \t3\na\t13\n▁\t3\n"
        );
        assert!(add_boundary_token("_\t0\n").is_err());
    }

    #[test]
    fn the_extra_lexicon_is_well_formed() {
        assert!(EXTRA_LEXICON.lines().count() > 1000);
        for line in EXTRA_LEXICON.lines() {
            let (word, phones) = line.split_once(" || ").expect(line);
            assert!(!word.contains(' ') && !phones.trim().is_empty(), "{line}");
        }
        for word in ["or ", "her ", "seem "] {
            assert!(EXTRA_LEXICON.lines().any(|line| line.starts_with(word)));
        }
    }

    #[test]
    fn the_wiktionary_words_are_well_formed() {
        // The sounds the downloaded dictionary uses.
        let sounds = "ˈˌːabdefhijklmnopstuvwxzæðŋɐɑɔəɚɛɜɡɪɹɾʃʊʌʒʔθᵻ\u{329}";
        let extra: std::collections::HashSet<&str> = EXTRA_LEXICON
            .lines()
            .filter_map(|line| line.split_once(" || "))
            .map(|(word, _)| word)
            .collect();
        let mut count = 0;
        for line in WIKTIONARY_LEXICON
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let (word, phones) = line.split_once(" || ").expect(line);
            assert!(!word.contains(' ') && word == word.to_lowercase(), "{line}");
            assert!(!extra.contains(word), "{word} is in both");
            assert!(phones.split(' ').all(|t| t.chars().count() == 1), "{line}");
            for c in phones.chars().filter(|c| *c != ' ') {
                assert!(sounds.contains(c), "{c} in {line}");
            }
            count += 1;
        }
        assert!(count > 20_000);
    }

    #[test]
    fn numbers_are_spoken() {
        let d = dictionary();
        for (text, spoken) in [
            ("42.", "forty two."),
            ("1,250", "one thousand two hundred fifty"),
            ("2026", "twenty twenty six"),
            ("2000", "two thousand"),
            ("3.14", "three point one four"),
            ("3:30", "three thirty"),
            ("$5", "five dollars"),
            ("50%", "fifty percent"),
            ("1st 22nd 30th", "first twenty second thirtieth"),
            ("007", "zero zero seven"),
        ] {
            assert_eq!(d.respell(text), spoken);
        }
    }
}
