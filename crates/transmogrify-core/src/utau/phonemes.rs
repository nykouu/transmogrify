//! From English words to the sounds a voicebank has.
//!
//! Words are looked up in the same pronunciation dictionary as ZipVoice
//! uses (IPA), turned into ARPAbet, and from there either used as they are
//! (English Arpasing banks) or into Japanese syllables, the way English is
//! written in katakana.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context as _, Result};

use super::bank::Bank;
use crate::spoken::EXTRA_LEXICON;

/// English sounds, as Arpasing banks name them.
pub const VOWELS: [&str; 15] = [
    "aa", "ae", "ah", "ao", "aw", "ay", "eh", "er", "ey", "ih", "iy", "ow", "oy", "uh", "uw",
];

pub fn is_vowel(phone: &str) -> bool {
    VOWELS.contains(&phone)
}

/// Pronunciations, as ARPAbet.
pub struct Lexicon {
    words: HashMap<String, Vec<&'static str>>,
}

impl Lexicon {
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut words = HashMap::new();
        for line in text.lines().chain(EXTRA_LEXICON.lines()) {
            let Some((word, phones)) = line.split_once("||") else {
                continue;
            };
            let word = word.trim();
            if word.is_empty() || word.starts_with('#') || word.contains(' ') {
                continue;
            }
            let phones = arpabet(phones);
            if !phones.is_empty() {
                // Later lines (the additions) win.
                words.insert(word.to_lowercase(), phones);
            }
        }
        Ok(Self { words })
    }

    #[cfg(test)]
    pub fn from_lines(lines: &str) -> Self {
        let words = lines
            .lines()
            .filter_map(|line| line.split_once("||"))
            .map(|(word, phones)| (word.trim().to_string(), arpabet(phones)))
            .collect();
        Self { words }
    }

    /// The sounds of a word; unknown words are spelled out letter by letter
    /// as they would be read.
    pub fn phones(&self, word: &str) -> Vec<&'static str> {
        let word = word.to_lowercase();
        let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        if let Some(phones) = self.words.get(word) {
            return phones.clone();
        }
        if let Some(stem) = word.strip_suffix("'s") {
            if let Some(phones) = self.words.get(stem) {
                let mut phones = phones.clone();
                phones.push("z");
                return phones;
            }
        }
        // Read it as it is written, roughly.
        let mut phones = Vec::new();
        for c in word.chars() {
            phones.extend_from_slice(match c {
                'a' => &["ae"][..],
                'b' => &["b"],
                'c' | 'k' | 'q' => &["k"],
                'd' => &["d"],
                'e' => &["eh"],
                'f' => &["f"],
                'g' => &["g"],
                'h' => &["hh"],
                'i' | 'y' => &["ih"],
                'j' => &["jh"],
                'l' => &["l"],
                'm' => &["m"],
                'n' => &["n"],
                'o' => &["aa"],
                'p' => &["p"],
                'r' => &["r"],
                's' => &["s"],
                't' => &["t"],
                'u' => &["ah"],
                'v' => &["v"],
                'w' => &["w"],
                'x' => &["k", "s"],
                'z' => &["z"],
                _ => &[],
            });
        }
        phones
    }
}

/// `h ə lˈ o ʊ` → `hh ah l ow`.
fn arpabet(ipa: &str) -> Vec<&'static str> {
    let tokens: Vec<String> = ipa
        .split_whitespace()
        .map(|t| t.replace(['ˈ', 'ˌ', 'ʲ'], ""))
        .filter(|t| !t.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].as_str();
        let next = tokens.get(i + 1).map(String::as_str).unwrap_or("");
        // Two letters for one sound.
        let pair = match (token, next) {
            ("t", "ʃ") => Some("ch"),
            ("d", "ʒ") => Some("jh"),
            ("e", "ɪ") => Some("ey"),
            ("a" | "ɑ", "ɪ") => Some("ay"),
            ("ɔ" | "o" | "ɔː", "ɪ") => Some("oy"),
            ("a" | "æ", "ʊ") => Some("aw"),
            ("o" | "ə", "ʊ") => Some("ow"),
            _ => None,
        };
        if let Some(phone) = pair {
            out.push(phone);
            i += 2;
            continue;
        }
        i += 1;
        if token == "̩" || token.ends_with('̩') {
            // The consonant before is a syllable of its own: “button”.
            if let Some(last) = out.pop() {
                out.extend(["ah", last]);
            }
            continue;
        }
        let base = token.trim_end_matches(['ː', '̃', '̧']);
        let phone = match base {
            "ɑ" | "a" => "aa",
            "æ" => "ae",
            "ʌ" | "ɐ" | "ə" => "ah",
            "ɔ" => "ao",
            "ɛ" | "e" => "eh",
            "ɜ" | "ɚ" | "ɝ" => "er",
            "ɪ" | "ᵻ" => "ih",
            "i" => "iy",
            "ʊ" => "uh",
            "u" => "uw",
            "o" => "ow",
            "b" => "b",
            "d" | "ɾ" => "d",
            "f" => "f",
            "ɡ" | "g" => "g",
            "h" => "hh",
            "k" | "x" | "c" => "k",
            "l" | "ɬ" => "l",
            "m" => "m",
            "n" => "n",
            "ŋ" => "ng",
            "p" => "p",
            "ɹ" | "r" => "r",
            "s" => "s",
            "ʃ" => "sh",
            "t" | "ʔ" => "t",
            "v" => "v",
            "w" => "w",
            "j" => "y",
            "z" => "z",
            "ʒ" => "zh",
            "θ" => "th",
            "ð" => "dh",
            _ => continue,
        };
        out.push(phone);
    }
    out
}

/// A Japanese syllable: ways to write it, best first, as kana and romaji.
#[derive(Debug, Clone, PartialEq)]
pub struct Mora {
    pub spellings: Vec<(&'static str, &'static str)>,
    /// The consonant, for banks that record it on its own (CVVC).
    pub consonant: &'static str,
    /// The vowel it ends on: a, i, u, e, o or n.
    pub vowel: &'static str,
    /// An English consonant with no vowel after it, which Japanese would
    /// give one: only the consonant should be heard.
    pub bare: bool,
}

/// Kana and romaji for a consonant and a vowel, best first.
fn spell(consonant: &str, vowel: &str) -> Vec<(&'static str, &'static str)> {
    macro_rules! row {
        ($($v:literal => [$(($k:literal, $r:literal)),*]),* $(,)?) => {
            match vowel { $($v => vec![$(($k, $r)),*],)* _ => vec![] }
        };
    }
    match consonant {
        "" => {
            row!("a" => [("あ", "a")], "i" => [("い", "i")], "u" => [("う", "u")], "e" => [("え", "e")], "o" => [("お", "o")])
        }
        "k" => {
            row!("a" => [("か", "ka")], "i" => [("き", "ki")], "u" => [("く", "ku")], "e" => [("け", "ke")], "o" => [("こ", "ko")])
        }
        "g" => {
            row!("a" => [("が", "ga")], "i" => [("ぎ", "gi")], "u" => [("ぐ", "gu")], "e" => [("げ", "ge")], "o" => [("ご", "go")])
        }
        "s" => {
            row!("a" => [("さ", "sa")], "i" => [("すぃ", "si"), ("し", "shi")], "u" => [("す", "su")], "e" => [("せ", "se")], "o" => [("そ", "so")])
        }
        "sh" => {
            row!("a" => [("しゃ", "sha")], "i" => [("し", "shi")], "u" => [("しゅ", "shu")], "e" => [("しぇ", "she"), ("せ", "se")], "o" => [("しょ", "sho")])
        }
        "z" => {
            row!("a" => [("ざ", "za")], "i" => [("ずぃ", "zi"), ("じ", "ji")], "u" => [("ず", "zu")], "e" => [("ぜ", "ze")], "o" => [("ぞ", "zo")])
        }
        "j" => {
            row!("a" => [("じゃ", "ja")], "i" => [("じ", "ji")], "u" => [("じゅ", "ju")], "e" => [("じぇ", "je"), ("ぜ", "ze")], "o" => [("じょ", "jo")])
        }
        "t" => {
            row!("a" => [("た", "ta")], "i" => [("てぃ", "ti"), ("ち", "chi")], "u" => [("とぅ", "tu"), ("つ", "tsu")], "e" => [("て", "te")], "o" => [("と", "to")])
        }
        "ch" => {
            row!("a" => [("ちゃ", "cha")], "i" => [("ち", "chi")], "u" => [("ちゅ", "chu")], "e" => [("ちぇ", "che"), ("て", "te")], "o" => [("ちょ", "cho")])
        }
        "d" => {
            row!("a" => [("だ", "da")], "i" => [("でぃ", "di"), ("じ", "ji")], "u" => [("どぅ", "du"), ("ず", "zu")], "e" => [("で", "de")], "o" => [("ど", "do")])
        }
        "n" => {
            row!("a" => [("な", "na")], "i" => [("に", "ni")], "u" => [("ぬ", "nu")], "e" => [("ね", "ne")], "o" => [("の", "no")])
        }
        "h" => {
            row!("a" => [("は", "ha")], "i" => [("ひ", "hi")], "u" => [("ふ", "fu")], "e" => [("へ", "he")], "o" => [("ほ", "ho")])
        }
        "f" => {
            row!("a" => [("ふぁ", "fa"), ("は", "ha")], "i" => [("ふぃ", "fi"), ("ひ", "hi")], "u" => [("ふ", "fu")], "e" => [("ふぇ", "fe"), ("へ", "he")], "o" => [("ふぉ", "fo"), ("ほ", "ho")])
        }
        "b" => {
            row!("a" => [("ば", "ba")], "i" => [("び", "bi")], "u" => [("ぶ", "bu")], "e" => [("べ", "be")], "o" => [("ぼ", "bo")])
        }
        "p" => {
            row!("a" => [("ぱ", "pa")], "i" => [("ぴ", "pi")], "u" => [("ぷ", "pu")], "e" => [("ぺ", "pe")], "o" => [("ぽ", "po")])
        }
        "m" => {
            row!("a" => [("ま", "ma")], "i" => [("み", "mi")], "u" => [("む", "mu")], "e" => [("め", "me")], "o" => [("も", "mo")])
        }
        "y" => {
            row!("a" => [("や", "ya")], "i" => [("い", "i")], "u" => [("ゆ", "yu")], "e" => [("いぇ", "ye"), ("え", "e")], "o" => [("よ", "yo")])
        }
        "r" => {
            row!("a" => [("ら", "ra")], "i" => [("り", "ri")], "u" => [("る", "ru")], "e" => [("れ", "re")], "o" => [("ろ", "ro")])
        }
        "w" => {
            row!("a" => [("わ", "wa")], "i" => [("うぃ", "wi"), ("い", "i")], "u" => [("う", "u")], "e" => [("うぇ", "we"), ("え", "e")], "o" => [("うぉ", "wo"), ("を", "wo"), ("お", "o")])
        }
        _ => vec![],
    }
}

/// The Japanese consonant for an English one.
fn japanese_consonant(phone: &str) -> &'static str {
    match phone {
        "b" | "v" => "b",
        "ch" => "ch",
        "d" => "d",
        "dh" | "z" => "z",
        "f" => "f",
        "g" => "g",
        "hh" => "h",
        "jh" | "zh" => "j",
        "k" => "k",
        "l" | "r" => "r",
        "m" => "m",
        "n" | "ng" => "n",
        "p" => "p",
        "s" | "th" => "s",
        "sh" => "sh",
        "t" => "t",
        "w" => "w",
        "y" => "y",
        _ => "",
    }
}

/// The Japanese vowels for an English vowel.
fn japanese_vowels(phone: &str) -> &'static [&'static str] {
    match phone {
        "aa" | "ae" | "ah" | "er" => &["a"],
        "ao" | "ow" => &["o"],
        "aw" => &["a", "u"],
        "ay" => &["a", "i"],
        "eh" => &["e"],
        "ey" => &["e", "i"],
        "ih" | "iy" => &["i"],
        "oy" => &["o", "i"],
        _ => &["u"],
    }
}

fn mora(consonant: &'static str, vowel: &'static str) -> Mora {
    let mut spellings = spell(consonant, vowel);
    // A bank that lacks the syllable still has the vowel.
    spellings.extend(spell("", vowel));
    Mora {
        spellings,
        consonant,
        vowel,
        bare: false,
    }
}

fn moraic_n() -> Mora {
    Mora {
        spellings: vec![("ん", "n")],
        consonant: "",
        vowel: "n",
        bare: false,
    }
}

/// One English word as Japanese syllables: “hello” → he ro u.
pub fn morae(phones: &[&str]) -> Vec<Mora> {
    let mut out = Vec::new();
    let mut waiting: Vec<&str> = Vec::new();
    for (i, phone) in phones.iter().enumerate() {
        if !is_vowel(phone) {
            waiting.push(phone);
            continue;
        }
        let last = waiting.pop();
        for consonant in waiting.drain(..) {
            out.push(alone(consonant));
        }
        let vowels = japanese_vowels(phone);
        let onset = last.map_or("", japanese_consonant);
        out.push(mora(onset, vowels[0]));
        for vowel in &vowels[1..] {
            out.push(mora("", vowel));
        }
        // “-er” at the end, and “r” after a vowel, are not said.
        if *phone == "er" && i + 1 == phones.len() {
            continue;
        }
    }
    for (n, consonant) in waiting.iter().enumerate() {
        let after_vowel = n == 0 && phones.len() > waiting.len();
        match *consonant {
            "n" | "m" | "ng" if after_vowel => out.push(moraic_n()),
            "r" if after_vowel => {}
            _ => out.push(alone(consonant)),
        }
    }
    out
}

/// A consonant without a vowel gets one, as in katakana.
fn alone(phone: &str) -> Mora {
    let consonant = japanese_consonant(phone);
    let vowel = match consonant {
        "t" | "d" => "o",
        "ch" | "j" => "i",
        _ => "u",
    };
    Mora {
        bare: true,
        ..mora(consonant, vowel)
    }
}

/// How a bank is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// English: “- hh”, “hh ah”, “ah l”…
    Arpasing,
    /// Japanese.
    Japanese {
        kana: bool,
        /// Aliases say which vowel comes before: “a か”.
        vcv: bool,
        /// Consonants after a vowel are recorded on their own: “a k”.
        vc: bool,
    },
}

impl Style {
    pub fn of(bank: &Bank) -> Self {
        let has = |alias: &str| bank.has(alias);
        let kana = ["あ", "- あ", "a あ", "か"].iter().any(|a| has(a));
        let romaji = ["a", "- a", "a a", "ka", "- ka"].iter().any(|a| has(a));
        let english = ["- aa", "aa", "hh ah", "- hh", "ah n", "iy"]
            .iter()
            .filter(|a| has(a))
            .count()
            >= 2;
        if english && !kana && !(romaji && has("ka")) {
            return Self::Arpasing;
        }
        let (a, ka) = if kana { ("あ", "か") } else { ("a", "ka") };
        Self::Japanese {
            kana,
            vcv: has(&format!("a {ka}")) || has(&format!("a {a}")) && has(&format!("i {ka}")),
            vc: has("a k") || has("a s"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipa_becomes_arpabet() {
        assert_eq!(arpabet("h ə lˈ o ʊ"), ["hh", "ah", "l", "ow"]);
        assert_eq!(arpabet("wˈ ɔː ɾ ɚ"), ["w", "ao", "d", "er"]);
        assert_eq!(arpabet("bˈ ʌ ʔ n ̩"), ["b", "ah", "t", "ah", "n"]);
        assert_eq!(arpabet("t ʃ ˈ e ɪ n d ʒ"), ["ch", "ey", "n", "jh"]);
    }

    fn spelled(word: &[&str]) -> String {
        morae(word)
            .iter()
            .map(|m| m.spellings[0].1)
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn english_becomes_japanese() {
        assert_eq!(spelled(&["hh", "ah", "l", "ow"]), "ha ro");
        assert_eq!(spelled(&["s", "t", "r", "iy", "t"]), "su to ri to");
        assert_eq!(spelled(&["k", "ae", "t"]), "ka to");
        assert_eq!(spelled(&["t", "ay", "m"]), "ta i n");
        assert_eq!(spelled(&["w", "ao", "t", "er"]), "wo ta");
        assert_eq!(spelled(&["ch", "ey", "n", "jh"]), "che i n ji");
        let lexicon = Lexicon::from_lines("voice || vˈ ɔ ɪ s");
        assert_eq!(lexicon.phones("Voice!"), ["v", "oy", "s"]);
        assert_eq!(lexicon.phones("zork"), ["z", "aa", "r", "k"]);
    }
}
