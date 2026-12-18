//! Text to phonemes: CMUdict first, the NRL letter-to-sound rules (NRL
//! Report 7948, 1976) for the rest, then connected-speech rules. From
//! Whackintalk's `g2p/`.

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::OnceLock;

use super::normalize::{normalize, Phrase};
use super::phonemes::parse_phone;
use super::prosody::{Terminal, Unit};

/// Marks the word after `[[emph +]]` and `[[emph -]]`.
pub const EMPH_UP: char = '\u{1}';
pub const EMPH_DOWN: char = '\u{2}';

/// The compiled CMU Pronouncing Dictionary that Whackintalk ships.
static CMUDICT: &[u8] = include_bytes!("../../../data/cmudict.gz");

struct Dictionary {
    alphabet: Vec<String>,
    entries: HashMap<String, Vec<u8>>,
}

fn dictionary() -> &'static Dictionary {
    static DICTIONARY: OnceLock<Dictionary> = OnceLock::new();
    DICTIONARY.get_or_init(|| {
        let mut text = String::new();
        if flate2::read::GzDecoder::new(CMUDICT)
            .read_to_string(&mut text)
            .is_err()
        {
            return Dictionary {
                alphabet: Vec::new(),
                entries: HashMap::new(),
            };
        }
        let (head, rest) = text.split_once('\n').unwrap_or((&text, ""));
        let alphabet = head.split(' ').map(str::to_string).collect();
        let entries = rest
            .split('\n')
            .filter_map(|line| line.split_once('\t'))
            .map(|(word, code)| (word.to_string(), code.as_bytes().to_vec()))
            .collect();
        Dictionary { alphabet, entries }
    })
}

/// A word's ARPAbet phonemes with stress digits, if the dictionary has it.
pub fn lookup(word: &str) -> Option<Vec<String>> {
    let d = dictionary();
    let code = d.entries.get(&word.to_lowercase())?;
    // The code is one character from '!' per phoneme (all ASCII).
    Some(
        code.iter()
            .map(|c| {
                d.alphabet
                    .get(usize::from(c.wrapping_sub(0x21)))
                    .cloned()
                    .unwrap_or_else(|| "_".into())
            })
            .collect(),
    )
}

// ── NRL rules ──────────────────────────────────────────────────────────────

struct Rule {
    left: Vec<u8>,
    matched: Vec<u8>,
    right: Vec<u8>,
    out: Vec<&'static str>,
}

fn rules() -> &'static HashMap<u8, Vec<Rule>> {
    static RULE_MAP: OnceLock<HashMap<u8, Vec<Rule>>> = OnceLock::new();
    RULE_MAP.get_or_init(|| {
        let mut map: HashMap<u8, Vec<Rule>> = HashMap::new();
        for line in RULES {
            // left[match]right=out; the first `[`, `]` and `=` after them.
            let open = line.find('[').expect("rule has [");
            let close = open + 1 + line[open + 1..].find(']').expect("rule has ]");
            let equals = close + 1 + line[close + 1..].find('=').expect("rule has =");
            let rule = Rule {
                left: line.as_bytes()[..open].to_vec(),
                matched: line.as_bytes()[open + 1..close].to_vec(),
                right: line.as_bytes()[close + 1..equals].to_vec(),
                out: line[equals + 1..].split_whitespace().collect(),
            };
            let key = rule.matched.first().copied().unwrap_or(b' ');
            map.entry(key).or_default().push(rule);
        }
        map
    })
}

const VOWEL_LETTERS: &[u8] = b"AEIOUY";
const CONSONANT_LETTERS: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";
const VOICED_LETTERS: &[u8] = b"BDVGJLMNRWZ";
const FRONT_LETTERS: &[u8] = b"EIY";
const SIBILANTS: &[&[u8]] = &[b"S", b"C", b"G", b"Z", b"X", b"J", b"CH", b"SH"];
const PALATALISING: &[&[u8]] = &[
    b"T", b"S", b"R", b"D", b"L", b"Z", b"N", b"J", b"TH", b"CH", b"SH",
];
const SUFFIXES: &[&[u8]] = &[b"ER", b"E", b"ES", b"ED", b"ING", b"ELY"];

/// A word's phonemes by the NRL rules, without stress.
pub fn letters_to_phonemes(word: &str) -> Vec<String> {
    let mut text = vec![b' '];
    text.extend(
        word.to_uppercase()
            .bytes()
            .filter(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'\'' || *b == b'-'),
    );
    text.push(b' ');
    let rules = rules();
    let mut out = Vec::new();
    let mut i = 1;
    let mut guard = 0;
    while i < text.len() - 1 {
        guard += 1;
        if guard > 10_000 {
            break;
        }
        let mut applied = false;
        if let Some(candidates) = rules.get(&text[i]) {
            for rule in candidates {
                if !text[i..].starts_with(&rule.matched)
                    || !match_left(&text, i, &rule.left)
                    || !match_right(&text, i + rule.matched.len(), &rule.right)
                {
                    continue;
                }
                out.extend(rule.out.iter().map(|p| p.to_string()));
                i += rule.matched.len();
                applied = true;
                break;
            }
        }
        if !applied {
            i += 1;
        }
    }
    out
}

fn match_left(text: &[u8], pos: usize, pattern: &[u8]) -> bool {
    let mut t = pos as isize - 1;
    let at = |t: isize| (t >= 0).then(|| text[t as usize]);
    let pair = |t: isize| (t >= 1).then(|| &text[t as usize - 1..=t as usize]);
    for &c in pattern.iter().rev() {
        match c {
            b'#' => {
                if !at(t).is_some_and(|ch| VOWEL_LETTERS.contains(&ch)) {
                    return false;
                }
                while at(t).is_some_and(|ch| VOWEL_LETTERS.contains(&ch)) {
                    t -= 1;
                }
            }
            b':' => {
                while at(t).is_some_and(|ch| CONSONANT_LETTERS.contains(&ch)) {
                    t -= 1;
                }
            }
            b'^' | b'.' | b'+' => {
                let set = match c {
                    b'^' => CONSONANT_LETTERS,
                    b'.' => VOICED_LETTERS,
                    _ => FRONT_LETTERS,
                };
                if !at(t).is_some_and(|ch| set.contains(&ch)) {
                    return false;
                }
                t -= 1;
            }
            b'&' | b'@' => {
                let set = if c == b'&' { SIBILANTS } else { PALATALISING };
                let Some(ch) = at(t) else { return false };
                if pair(t).is_some_and(|p| set.contains(&p)) {
                    t -= 2;
                } else if set.contains(&&[ch][..]) {
                    t -= 1;
                } else {
                    return false;
                }
            }
            _ => {
                if at(t) != Some(c) {
                    return false;
                }
                t -= 1;
            }
        }
    }
    true
}

fn match_right(text: &[u8], pos: usize, pattern: &[u8]) -> bool {
    let mut t = pos;
    let n = text.len();
    for &c in pattern {
        match c {
            b'#' => {
                if !(t < n && VOWEL_LETTERS.contains(&text[t])) {
                    return false;
                }
                while t < n && VOWEL_LETTERS.contains(&text[t]) {
                    t += 1;
                }
            }
            b':' => {
                while t < n && CONSONANT_LETTERS.contains(&text[t]) {
                    t += 1;
                }
            }
            b'^' | b'.' | b'+' => {
                let set = match c {
                    b'^' => CONSONANT_LETTERS,
                    b'.' => VOICED_LETTERS,
                    _ => FRONT_LETTERS,
                };
                if !(t < n && set.contains(&text[t])) {
                    return false;
                }
                t += 1;
            }
            b'&' | b'@' => {
                let set = if c == b'&' { SIBILANTS } else { PALATALISING };
                if t >= n {
                    return false;
                }
                if set.contains(&&text[t..(t + 2).min(n)]) {
                    t += 2;
                } else if set.contains(&&text[t..t + 1]) {
                    t += 1;
                } else {
                    return false;
                }
            }
            b'%' => {
                let rest = &text[t.min(n)..];
                match SUFFIXES.iter().find(|s| rest.starts_with(s)) {
                    Some(s) => t += s.len(),
                    None => return false,
                }
            }
            _ => {
                if !(t < n && text[t] == c) {
                    return false;
                }
                t += 1;
            }
        }
    }
    true
}

fn vowel_phone(p: &str) -> bool {
    matches!(
        p,
        "AA" | "AE"
            | "AH"
            | "AO"
            | "AW"
            | "AX"
            | "AY"
            | "EH"
            | "ER"
            | "EY"
            | "IH"
            | "IY"
            | "OW"
            | "OY"
            | "UH"
            | "UW"
    )
}

/// Stress for a rule-derived pronunciation: the first full vowel, past an
/// unstressed prefix, and secondary two syllables on in long words.
pub fn guess_stress(phones: Vec<String>, word: &str) -> Vec<String> {
    let vowels: Vec<usize> = (0..phones.len())
        .filter(|&i| vowel_phone(&phones[i]))
        .collect();
    if vowels.is_empty() {
        return phones;
    }
    let lower = word.to_ascii_lowercase();
    let prefixed = [
        "a", "be", "de", "re", "in", "un", "con", "com", "ex", "pre", "pro", "per", "sur", "to",
    ]
    .iter()
    .any(|prefix| {
        lower.starts_with(prefix)
            && lower.len() >= prefix.len() + 3
            && lower.as_bytes()[prefix.len()..prefix.len() + 3]
                .iter()
                .all(u8::is_ascii_lowercase)
    });
    let primary = usize::from(vowels.len() > 1 && prefixed);
    phones
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            if !vowel_phone(&p) {
                return p;
            }
            let syllable = vowels.iter().position(|&v| v == i).unwrap_or(0);
            if syllable == primary {
                p + "1"
            } else if vowels.len() >= 4 && syllable == primary + 2 {
                p + "2"
            } else {
                p + "0"
            }
        })
        .collect()
}

// ── Words ──────────────────────────────────────────────────────────────────

/// A word's phonemes, from the dictionary (or a form of a word in it), else
/// by rule.
pub fn word_to_phones(word: &str) -> Vec<String> {
    let clean: String = word
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '\'' || *c == '-')
        .collect();
    if clean.is_empty() {
        return Vec::new();
    }
    if let Some(hit) = lookup(&clean).or_else(|| strip_suffix(&clean)) {
        return hit;
    }
    guess_stress(letters_to_phonemes(&clean), &clean)
}

fn strip_stress(p: &str) -> &str {
    p.strip_suffix(['0', '1', '2']).unwrap_or(p)
}

fn voiced(p: &str) -> bool {
    !matches!(p, "P" | "T" | "K" | "F" | "TH" | "S" | "SH" | "CH" | "HH")
}

fn plural(base: &[String]) -> Vec<String> {
    let last = strip_stress(base.last().map_or("", String::as_str));
    if matches!(last, "S" | "Z" | "SH" | "ZH" | "CH" | "JH") {
        vec!["IH0".into(), "Z".into()]
    } else {
        vec![if voiced(last) { "Z" } else { "S" }.into()]
    }
}

fn with(mut base: Vec<String>, more: Vec<String>) -> Vec<String> {
    base.extend(more);
    base
}

fn strip_suffix(word: &str) -> Option<Vec<String>> {
    let lower = word.to_lowercase();
    let cut = |n: usize| lower.get(..lower.len() - n).and_then(lookup);
    if lower.ends_with("'s") || lower.ends_with("s'") {
        if let Some(base) = cut(2) {
            let more = plural(&base);
            return Some(with(base, more));
        }
    }
    if lower.ends_with('s') && lower.len() > 3 {
        if let Some(base) = cut(1) {
            let more = plural(&base);
            return Some(with(base, more));
        }
        if lower.ends_with("es") {
            if let Some(base) = cut(2) {
                let more = plural(&base);
                return Some(with(base, more));
            }
        }
    }
    if lower.ends_with("ed") && lower.len() > 4 {
        if let Some(base) = cut(2).or_else(|| cut(1)) {
            let last = strip_stress(base.last().map_or("", String::as_str)).to_string();
            let more = if last == "T" || last == "D" {
                vec!["IH0".into(), "D".into()]
            } else {
                vec![if voiced(&last) { "D" } else { "T" }.into()]
            };
            return Some(with(base, more));
        }
    }
    if lower.ends_with("ing") && lower.len() > 5 {
        if let Some(base) = cut(3) {
            return Some(with(base, vec!["IH0".into(), "NG".into()]));
        }
    }
    None
}

// ── Connected speech ───────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Spoken {
    key: &'static str,
    stress: u8,
    emphasis: i8,
    word: usize,
}

fn vowel_key(key: &str) -> bool {
    matches!(
        key,
        "IY" | "IH"
            | "EH"
            | "AE"
            | "AA"
            | "AO"
            | "UH"
            | "UW"
            | "AH"
            | "ER"
            | "AX"
            | "EY"
            | "AY"
            | "OW"
            | "AW"
            | "OY"
    )
}

/// "button" B AH T EN: a schwa before a final nasal or /l/ becomes a
/// syllabic consonant, within a word.
fn syllabify(phones: &[Spoken]) -> Vec<Spoken> {
    let triggers = [
        "P", "B", "T", "D", "K", "G", "F", "V", "TH", "DH", "S", "Z", "SH", "ZH", "CH", "JH", "M",
        "N", "NG",
    ];
    let mut out: Vec<Spoken> = Vec::new();
    let mut i = 0;
    while i < phones.len() {
        let p = &phones[i];
        let next = phones.get(i + 1);
        let after = phones.get(i + 2);
        let schwa = p.key == "AX" || (p.key == "AH" && p.stress == 0);
        let target = next.and_then(|n| match n.key {
            "N" => Some("EN"),
            "M" => Some("EM"),
            "L" => Some("EL"),
            _ => None,
        });
        let closes = match (after, next) {
            (None, _) => true,
            (Some(a), Some(n)) if a.word != n.word => true,
            (Some(a), _) => !vowel_key(a.key),
        };
        let prev = out.last();
        let internal =
            prev.is_some_and(|prev| prev.word == p.word) && next.is_some_and(|n| n.word == p.word);
        if let (true, 0, Some(target), true, Some(prev), Some(next), true) =
            (schwa, p.stress, target, internal, prev, next, closes)
        {
            if triggers.contains(&prev.key) {
                out.push(Spoken {
                    key: target,
                    stress: 0,
                    emphasis: if p.emphasis != 0 {
                        p.emphasis
                    } else {
                        next.emphasis
                    },
                    word: next.word,
                });
                i += 2;
                continue;
            }
        }
        out.push(p.clone());
        i += 1;
    }
    out
}

/// "butter" B AH DX ER: /t/ and /d/ flap between a vowel or /r/ and an
/// unstressed vowel (or syllabic /l/).
fn flap(mut phones: Vec<Spoken>) -> Vec<Spoken> {
    for i in 1..phones.len().saturating_sub(1) {
        if phones[i].key != "T" && phones[i].key != "D" {
            continue;
        }
        let prev = &phones[i - 1];
        let next = &phones[i + 1];
        let prev_ok = vowel_key(prev.key) || prev.key == "R" || prev.key == "ER";
        let next_ok = (vowel_key(next.key) && next.stress == 0) || next.key == "EL";
        if prev_ok && next_ok {
            phones[i].key = "DX";
        }
    }
    phones
}

/// Words reduced in connected speech.
const FUNCTION_WORDS: &[&str] = &[
    "a", "an", "the", "of", "to", "in", "on", "at", "by", "for", "from", "with", "and", "or",
    "but", "as", "is", "was", "are", "were", "be", "been", "am", "that", "this", "it", "its", "he",
    "she", "we", "you", "they", "them", "his", "her", "their", "our", "your", "my", "me", "him",
    "us", "do", "does", "did", "has", "have", "had", "will", "would", "can", "could", "shall",
    "should", "may", "might", "must", "not", "no", "so", "if", "than", "then", "there",
];

/// Consonants that merge rather than repeat across a word boundary.
const MERGEABLE: &[&str] = &[
    "P", "B", "T", "D", "K", "G", "F", "V", "S", "Z", "SH", "ZH", "TH", "DH", "M", "N", "NG", "L",
    "R",
];

pub fn phonemize(text: &str) -> (Vec<Unit>, Vec<(usize, Terminal)>) {
    phonemize_phrases(&normalize(text))
}

fn phonemize_phrases(phrases: &[Phrase]) -> (Vec<Unit>, Vec<(usize, Terminal)>) {
    let mut units = Vec::new();
    let mut terminals = Vec::new();
    for (index, phrase) in phrases.iter().enumerate() {
        terminals.push((index, phrase.terminal));
        let mut phones = Vec::new();
        for (w, raw) in phrase.words.iter().enumerate() {
            let mut word = raw.as_str();
            let mut emphasis = 0;
            while let Some(c) = word
                .chars()
                .next()
                .filter(|c| *c == EMPH_UP || *c == EMPH_DOWN)
            {
                emphasis = if c == EMPH_UP { 1 } else { -1 };
                word = &word[c.len_utf8()..];
            }
            let reduce = emphasis == 0
                && FUNCTION_WORDS.contains(&word.to_lowercase().as_str())
                && phrase.words.len() > 1;
            let mut word_phones: Vec<Spoken> = word_to_phones(word)
                .iter()
                .map(|symbol| parse_phone(symbol))
                .filter(|(key, _)| *key != "_")
                .map(|(key, stress)| Spoken {
                    key,
                    stress: if reduce { 0 } else { stress },
                    emphasis: 0,
                    word: w,
                })
                .collect();
            if emphasis != 0 {
                if let Some(peak) = word_phones.iter().map(|p| p.stress).max() {
                    for p in word_phones.iter_mut().filter(|p| p.stress == peak) {
                        p.emphasis = emphasis;
                    }
                }
            }
            phones.extend(word_phones);
        }
        for p in flap(syllabify(&phones)) {
            if let Some(Unit::Phone { key, .. }) = units.last() {
                if *key == p.key && MERGEABLE.contains(&p.key) {
                    continue;
                }
            }
            units.push(Unit::Phone {
                key: p.key,
                stress: p.stress,
                phrase: index,
                emphasis: p.emphasis,
            });
        }
        if phrase.pause_after > 0.0 {
            units.push(Unit::Pause(phrase.pause_after));
        }
    }
    (units, terminals)
}

/// The NRL rules, as `left[match]right=phonemes`.
pub(super) static RULES: &[&str] = &[
    "[ ]=",
    "['']=",
    "[-]=",
    "[.]=",
    "[,]=",
    "[?]=",
    "[!]=",
    "[:]=",
    "[;]=",
    " [ARE] =AA R",
    " [AR]O=AX R",
    "[AR]#=EH R",
    " ^[AS]#=EY S",
    "[A]WA=AX",
    "[AW]=AO",
    " :[ANY]=EH N IY",
    "[A]^+#=EY",
    "#:[ALLY]=AX L IY",
    " [AL]#=AX L",
    "[AGAIN]=AX G EH N",
    "#:[AG]E=IH JH",
    "[A]^%=EY",
    "[A]^+:#=AE",
    " :[A]^+ =EY",
    " [ARR]=AX R",
    "[ARR]=AE R",
    " ^[AR] =AA R",
    "[AR]=AA R",
    "[AIR]=EH R",
    "[AI]=EY",
    "[AY]=EY",
    "[AU]=AO",
    "#:[AL] =AX L",
    "#:[ALS] =AX L Z",
    "[ALK]=AO K",
    "[AL]^=AO L",
    " :[ABLE]=EY B AX L",
    "[ABLE]=AX B AX L",
    "[ANG]+=EY N JH",
    "[A]=AE",
    " [BE]^#=B IH",
    "[BEING]=B IY IH NG",
    " [BOTH] =B OW TH",
    " [BUS]#=B IH Z",
    "[BUIL]=B IH L",
    "[B]=B",
    " [CH]^=K",
    "^E[CH]=K",
    "[CH]=CH",
    " S[CI]#=S AY",
    "[CI]A=SH",
    "[CI]O=SH",
    "[CI]EN=SH",
    "[C]+=S",
    "[CK]=K",
    "[COM]%=K AH M",
    "[C]=K",
    "#:[DED] =D IH D",
    ".E[D] =D",
    "#:^E[D] =T",
    " [DE]^#=D IH",
    " [DO] =D UW",
    " [DOES]=D AH Z",
    " [DOING]=D UW IH NG",
    " [DOW]=D AW",
    "[DU]A=JH UW",
    "[D]=D",
    "#:[E] =",
    "'^:[E] =",
    " :[E] =IY",
    "#[ED] =D",
    "#:[E]D =",
    "[EV]ER=EH V",
    "[E]^%=IY",
    "[ERI]#=IY R IY",
    "[ERI]=EH R IH",
    "#:[ER]#=ER",
    "[ER]#=EH R",
    "[ER]=ER",
    " [EVEN]=IY V EH N",
    "#:[E]W=",
    "@[EW]=UW",
    "[EW]=Y UW",
    "[E]O=IY",
    "#:&[ES] =IH Z",
    "#:[E]S =",
    "#:[ELY] =L IY",
    "#:[EMENT]=M EH N T",
    "[EFUL]=F UH L",
    "[EE]=IY",
    "[EARN]=ER N",
    " [EAR]^=ER",
    "[EAD]=EH D",
    "#:[EA] =IY AX",
    "[EA]SU=EH",
    "[EA]=IY",
    "[EIGH]=EY",
    "[EI]=IY",
    " [EYE]=AY",
    "[EY]=IY",
    "[EU]=Y UW",
    "[E]=EH",
    "[FUL]=F UH L",
    "[F]=F",
    "[GIV]=G IH V",
    " [G]I^=G",
    "[GE]T=G EH",
    "SU[GGES]=G JH EH S",
    "[GG]=G",
    " B#[G]=G",
    "[G]+=JH",
    "[GREAT]=G R EY T",
    "#[GH]=",
    "[G]=G",
    " [HAV]=HH AE V",
    " [HERE]=HH IY R",
    " [HOUR]=AW ER",
    "[HOW]=HH AW",
    "[H]#=HH",
    "[H]=",
    " [IN]=IH N",
    " [I] =AY",
    "[IN]D=AY N",
    "[IER]=IY ER",
    "#:R[IED] =IY D",
    "[IED] =AY D",
    "[IEN]=IY EH N",
    "[IE]T=AY EH",
    " :[I]%=AY",
    "[I]%=IY",
    "[IE]=IY",
    "[I]^+:#=IH",
    "[IR]#=AY R",
    "[IZ]%=AY Z",
    "[IS]%=AY Z",
    "[I]D%=AY",
    "+^[I]^+=IH",
    "[I]T%=AY",
    "#:^[I]^+=IH",
    "[I]^+=AY",
    "[IR]=ER",
    "[IGH]=AY",
    "[ILD]=AY L D",
    "[IGN] =AY N",
    "[IGN]^=AY N",
    "[IGN]%=AY N",
    "[IQUE]=IY K",
    "[I]=IH",
    "[J]=JH",
    " [K]N=",
    "[K]=K",
    "[LO]C#=L OW",
    "L[L]=",
    "#:^[L]%=AX L",
    "[LEAD]=L IY D",
    "[L]=L",
    "[MOV]=M UW V",
    "[M]=M",
    "E[NG]+=N JH",
    "[NG]R=NG G",
    "[NG]#=NG G",
    "[NGL]%=NG G AX L",
    "[NG]=NG",
    "[NK]=NG K",
    " [NOW] =N AW",
    "[N]=N",
    "[OF] =AX V",
    "[OROUGH]=ER OW",
    "#:[OR] =ER",
    "#:[ORS] =ER Z",
    "[OR]=AO R",
    " [ONE]=W AH N",
    "[OW]=OW",
    " [OVER]=OW V ER",
    "[OV]=AH V",
    "[O]^%=OW",
    "[O]^EN=OW",
    "[O]^I#=OW",
    "[OL]D=OW L",
    "[OUGHT]=AO T",
    "[OUGH]=AH F",
    " [OU]=AW",
    "H[OU]S#=AW",
    "[OUS]=AX S",
    "[OUR]=AO R",
    "[OULD]=UH D",
    "^[OU]^L=AH",
    "[OUP]=UW P",
    "[OU]=AW",
    "[OY]=OY",
    "[OING]=OW IH NG",
    "[OI]=OY",
    "[OOR]=AO R",
    "[OOK]=UH K",
    "[OOD]=UH D",
    "[OO]=UW",
    "[O]E=OW",
    "[O] =OW",
    "[OA]=OW",
    " [ONLY]=OW N L IY",
    " [ONCE]=W AH N S",
    "[ON'T]=OW N T",
    "C[O]N=AA",
    "[O]NG=AO",
    " :^[O]N=AH",
    "I[ON]=AX N",
    "#:[ON] =AX N",
    "#^[ON]=AX N",
    "[O]ST =OW",
    "[OF]^=AO F",
    "[OTHER]=AH DH ER",
    "[OSS] =AO S",
    "#^:[OM]=AH M",
    "[O]=AA",
    "[PH]=F",
    "[PEOP]=P IY P",
    "[POW]=P AW",
    "[PUT] =P UH T",
    "[P]=P",
    "[QUAR]=K W AO R",
    "[QU]=K W",
    "[Q]=K",
    " [RE]^#=R IY",
    "[R]=R",
    "[SH]=SH",
    "#[SION]=ZH AX N",
    "[SOME]=S AH M",
    "#[SUR]#=ZH ER",
    "[SUR]#=SH ER",
    "#[SU]#=ZH UW",
    "#[SSU]#=SH UW",
    "#[SED] =Z D",
    "#[S]#=Z",
    "[SAID]=S EH D",
    "^[SION]=SH AX N",
    "[S]S=",
    ".[S] =Z",
    "#:.E[S] =Z",
    "#:^##[S] =Z",
    "#:^#[S] =S",
    "U[S] =S",
    " :#[S] =Z",
    " [SCH]=S K",
    "[S]C+=",
    "#[SM]=Z M",
    "#[SN]'=Z AX N",
    "[S]=S",
    " [THE] =DH AX",
    "[TO] =T UW",
    "[THAT] =DH AE T",
    " [THIS] =DH IH S",
    " [THEY]=DH EY",
    " [THERE]=DH EH R",
    "[THER]=DH ER",
    "[THEIR]=DH EH R",
    " [THAN] =DH AE N",
    " [THEM] =DH EH M",
    "[THESE] =DH IY Z",
    " [THEN]=DH EH N",
    "[THROUGH]=TH R UW",
    "[THOSE]=DH OW Z",
    "[THOUGH] =DH OW",
    " [THUS]=DH AH S",
    "[TH]=TH",
    "#:[TED] =T IH D",
    "S[TI]#N=CH",
    "[TI]O=SH",
    "[TI]A=SH",
    "[TIEN]=SH AX N",
    "[TUR]#=CH ER",
    "[TU]A=CH UW",
    " [TWO]=T UW",
    "[T]=T",
    " [UN]I=Y UW N",
    " [UN]=AH N",
    " [UPON]=AX P AO N",
    "@[UR]#=UH R",
    "[UR]#=Y UH R",
    "[UR]=ER",
    "[U]^ =AH",
    "[U]^^=AH",
    "[UY]=AY",
    " G[U]#=",
    "G[U]%=W",
    "G[U]#=W",
    "#N[U]=Y UW",
    "@[U]=UW",
    "[U]=Y UW",
    "[VIEW]=V Y UW",
    "[V]=V",
    " [WERE]=W ER",
    "[WA]S=W AA",
    "[WA]T=W AA",
    "[WHERE]=W EH R",
    "[WHAT]=W AA T",
    "[WHOL]=HH OW L",
    "[WHO]=HH UW",
    "[WH]=W",
    "[WAR]=W AO R",
    "[WOR]^=W ER",
    "[WR]=R",
    "[W]=W",
    " [X]=Z",
    "[X]=K S",
    "[YOUNG]=Y AH NG",
    " [YOU]=Y UW",
    " [YES]=Y EH S",
    " [Y]=Y",
    "#^:[Y] =IY",
    "#^:[Y]I=IY",
    " :[Y] =AY",
    " :[Y]#=AY",
    " :[Y]^+:#=IH",
    " :[Y]^#=AY",
    "[Y]=IH",
    "[Z]=Z",
    "[0]=Z IY R OW",
    "[1]=W AH N",
    "[2]=T UW",
    "[3]=TH R IY",
    "[4]=F AO R",
    "[5]=F AY V",
    "[6]=S IH K S",
    "[7]=S EH V AX N",
    "[8]=EY T",
    "[9]=N AY N",
];
