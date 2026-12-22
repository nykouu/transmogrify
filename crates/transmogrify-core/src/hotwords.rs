//! Words to listen for: names, game terms and other words speech
//! recognition does not know. The recognizer is nudged towards them while
//! it decodes (sherpa-onnx's hotwords, with beam search), so they are heard
//! as they are written.
//!
//! That is not always enough for names, which come out spelled as other
//! words that sound like them ("Kosi" for "Kousei"), so afterwards words
//! that sound like one listened for are written as it is
//! ([`SoundsLike`]).
//!
//! The recognizer takes them as its own pieces of words, so each is split
//! the way Parakeet's tokenizer (SentencePiece BPE) would: pieces merge in
//! the order of their number in `tokens.txt`.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};

/// Starts a word, in the tokenizer's pieces.
const WORD_START: char = '▁';

/// Splits text into the recognizer's pieces of words.
pub struct Tokenizer {
    ids: HashMap<String, u32>,
}

impl Tokenizer {
    pub fn read(tokens: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(tokens)
            .with_context(|| format!("could not read {}", tokens.display()))?;
        Ok(Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        let ids = text
            .lines()
            .filter_map(|line| {
                let (piece, id) = line.rsplit_once(' ')?;
                Some((piece.to_string(), id.parse().ok()?))
            })
            .collect();
        Self { ids }
    }

    /// The pieces of `text`, or None if it has a letter the recognizer
    /// cannot write.
    pub fn encode(&self, text: &str) -> Option<Vec<String>> {
        let mut pieces = Vec::new();
        for word in text.split_whitespace() {
            pieces.extend(self.encode_word(word)?);
        }
        (!pieces.is_empty()).then_some(pieces)
    }

    fn encode_word(&self, word: &str) -> Option<Vec<String>> {
        let mut pieces: Vec<String> = std::iter::once(WORD_START)
            .chain(word.chars())
            .map(String::from)
            .collect();
        // "▁" may only be written joined to the first letter.
        if !self.ids.contains_key(&pieces[0]) {
            let first = pieces.remove(1);
            pieces[0].push_str(&first);
        }
        if pieces.iter().any(|piece| !self.ids.contains_key(piece)) {
            return None;
        }
        // Join the pair learned first, again and again.
        loop {
            let best = pieces
                .windows(2)
                .enumerate()
                .filter_map(|(n, pair)| {
                    let joined = format!("{}{}", pair[0], pair[1]);
                    self.ids.get(&joined).map(|&id| (id, n))
                })
                .min();
            let Some((_, n)) = best else {
                break;
            };
            let next = pieces.remove(n + 1);
            pieces[n].push_str(&next);
        }
        Some(pieces)
    }
}

/// The words, one per line in the recognizer's pieces, as sherpa-onnx
/// reads hotwords. Words it cannot write are left out.
pub fn hotwords(tokenizer: &Tokenizer, words: &[String]) -> String {
    words
        .iter()
        .filter_map(|word| tokenizer.encode(word.trim()))
        .map(|pieces| pieces.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// How far apart, at most, the sounds of a word heard and a word listened
/// for may be, per sound.
const CLOSE_ENOUGH: f32 = 0.4;
/// The same, when every word heard is an English word: the recognizer
/// more likely heard right. "Gravel pit" is still "Gravelpit".
const CLOSE_ENOUGH_ENGLISH: f32 = 0.15;
/// Words shorter than this, in sounds, are too easily confused.
const FEWEST_SOUNDS: usize = 3;
/// Most words a word listened for may have been heard as.
const MOST_WORDS: usize = 3;

/// Writes words that sound like one listened for as that word.
pub struct SoundsLike {
    /// Each word listened for, and its sounds.
    words: Vec<(String, Vec<String>)>,
}

impl SoundsLike {
    pub fn new(words: &[String]) -> Self {
        let words = words
            .iter()
            .map(|word| word.trim().to_string())
            .filter(|word| !word.is_empty())
            .filter_map(|word| {
                let sounds = sounds(&word);
                (sounds.len() >= FEWEST_SOUNDS).then_some((word, sounds))
            })
            .collect();
        Self { words }
    }

    /// `text` with what sounds like a word listened for written as it.
    /// Words the recognizer writes in one piece are common words, which
    /// are left alone: "man" stays "man" though "Mann" is listened for.
    pub fn correct(&self, text: &str, tokenizer: &Tokenizer) -> String {
        if self.words.is_empty() {
            return text.to_string();
        }
        let heard: Vec<&str> = text.split_whitespace().collect();
        let mut out: Vec<String> = Vec::new();
        let mut i = 0;
        while i < heard.len() {
            let mut best: Option<(f32, usize, &str)> = None;
            for count in 1..=MOST_WORDS.min(heard.len() - i) {
                let window = &heard[i..i + count];
                let bare: Vec<String> = window.iter().map(|w| bare_word(w)).collect();
                // A word ends a sentence or a clause: nothing joins across.
                if window[..count - 1]
                    .iter()
                    .any(|w| w.ends_with(|c: char| !c.is_alphanumeric()))
                {
                    break;
                }
                // Only words: not numbers, letters said one by one or paths.
                let wordlike = |w: &String| {
                    w.chars().count() > 1 && w.chars().all(|c| c.is_alphabetic() || c == '\'')
                };
                if !bare.iter().all(wordlike) {
                    break;
                }
                let common = bare
                    .iter()
                    .all(|w| tokenizer.encode(w).is_some_and(|pieces| pieces.len() == 1));
                if common {
                    continue;
                }
                let english = bare
                    .iter()
                    .all(|w| crate::classic::macintalk::g2p::lookup(w).is_some());
                let close_enough = if english {
                    CLOSE_ENOUGH_ENGLISH
                } else {
                    CLOSE_ENOUGH
                };
                let joined = bare.join(" ");
                let heard_sounds = sounds(&joined);
                for (word, want) in &self.words {
                    // Already written as it ("VRChat's" too), or reaching
                    // past it.
                    let written = bare.iter().any(|heard| {
                        let heard = heard.to_lowercase();
                        word.split_whitespace()
                            .any(|part| heard.starts_with(&part.to_lowercase()))
                    });
                    if written {
                        continue;
                    }
                    if !same_start(&heard_sounds, want) {
                        continue;
                    }
                    let distance = distance(&heard_sounds, want);
                    if distance <= close_enough && best.is_none_or(|(d, _, _)| distance < d) {
                        best = Some((distance, count, word.as_str()));
                    }
                }
            }
            match best {
                Some((_, count, word)) => {
                    let last = heard[i + count - 1];
                    let before: String = heard[i]
                        .chars()
                        .take_while(|c| !c.is_alphanumeric())
                        .collect();
                    let after: String = last
                        .chars()
                        .rev()
                        .take_while(|c| !c.is_alphanumeric())
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    out.push(format!("{before}{word}{after}"));
                    i += count;
                }
                None => {
                    out.push(heard[i].to_string());
                    i += 1;
                }
            }
        }
        out.join(" ")
    }
}

/// The word without punctuation around it.
fn bare_word(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
        .to_string()
}

/// The sounds of `text`, without stress.
fn sounds(text: &str) -> Vec<String> {
    text.split_whitespace()
        .flat_map(crate::classic::macintalk::g2p::word_to_phones)
        .map(|phone| phone.trim_end_matches(['0', '1', '2']).to_string())
        .collect()
}

fn vowel(sound: &str) -> bool {
    sound.starts_with(['A', 'E', 'I', 'O', 'U'])
}

/// Consonants told apart only by the voice, or barely: "s" and "z".
const NEAR: &[(&str, &str)] = &[
    ("P", "B"),
    ("T", "D"),
    ("K", "G"),
    ("F", "V"),
    ("S", "Z"),
    ("TH", "DH"),
    ("SH", "ZH"),
    ("CH", "JH"),
    ("N", "NG"),
    ("T", "DX"),
    ("D", "DX"),
];

fn near(a: &str, b: &str) -> bool {
    (vowel(a) && vowel(b))
        || NEAR
            .iter()
            .any(|&(x, y)| (a, b) == (x, y) || (a, b) == (y, x))
}

/// Whether both start alike: a name misheard keeps its first sound.
fn same_start(a: &[String], b: &[String]) -> bool {
    match (a.first(), b.first()) {
        (Some(x), Some(y)) => x == y || near(x, y),
        _ => false,
    }
}

/// Edits from one to the other, per sound of the longer. Sounds that are
/// near each other count half: vowels, which accents and recognizers
/// change, and consonants told apart only by the voice.
fn distance(a: &[String], b: &[String]) -> f32 {
    let mut row: Vec<f32> = (0..=b.len()).map(|n| n as f32).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = (i + 1) as f32;
        for (j, y) in b.iter().enumerate() {
            let change = if x == y {
                0.0
            } else if near(x, y) {
                0.5
            } else {
                1.0
            };
            let next = (row[j] + 1.0).min(row[j + 1] + 1.0).min(diagonal + change);
            diagonal = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()] / a.len().max(b.len()).max(1) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokenizer() -> Tokenizer {
        // Learned in this order: "▁t", "▁th", "he", "▁the", "▁VR", ...
        Tokenizer::parse(
            "<unk> 0\n▁t 1\n▁th 2\nhe 3\n▁the 4\n▁V 5\n▁VR 6\nat 7\nCh 8\n▁ 9\nt 10\nh 11\ne 12\nV 13\nR 14\nC 15\na 16\n",
        )
    }

    #[test]
    fn pieces_join_in_the_order_they_were_learned() {
        let t = tokenizer();
        assert_eq!(t.encode("the").unwrap(), ["▁the"]);
        assert_eq!(t.encode("VRChat").unwrap(), ["▁VR", "Ch", "at"]);
        assert_eq!(t.encode("the VRChat").unwrap(), ["▁the", "▁VR", "Ch", "at"]);
        // No "x" to write it with.
        assert_eq!(t.encode("tax"), None);
    }

    #[test]
    fn what_sounds_like_a_name_is_written_as_it() {
        let t = tokenizer();
        let names = SoundsLike::new(&[
            "Kousei".to_string(),
            "Mann Co".into(),
            "Dustbowl".into(),
            "Aimbot".into(),
            "Nykouu".into(),
        ]);
        for (heard, want) in [
            ("Hey Kosi, are you there?", "Hey Kousei, are you there?"),
            ("from the Manco store.", "from the Mann Co store."),
            ("respawned on Dustball.", "respawned on Dustbowl."),
            ("Neku just respawned", "Nykouu just respawned"),
            ("Kousei is here", "Kousei is here"),
            // Too far apart, or starting with another sound.
            ("Cosmo is here", "Cosmo is here"),
            ("Busty bowl", "Busty bowl"),
            ("I bought it", "I bought it"),
            // "n" is not "m".
            ("my username is Nyko", "my username is Nyko"),
            ("the weather is nice today", "the weather is nice today"),
        ] {
            assert_eq!(names.correct(heard, &t), want);
        }
    }

    #[test]
    fn words_become_lines() {
        let t = tokenizer();
        let words = ["the".to_string(), "tax".into(), " VRChat ".into()];
        assert_eq!(hotwords(&t, &words), "▁the\n▁VR Ch at");
    }
}
