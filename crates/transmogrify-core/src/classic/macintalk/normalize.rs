//! Written English to words in intonational phrases: numbers, money, times,
//! abbreviations and acronyms. From Whackintalk's `g2p/normalize.ts`, with
//! JavaScript's ASCII-only `\w` and `\d` kept.

use std::sync::OnceLock;

use regex::Regex;

use super::prosody::Terminal;

pub struct Phrase {
    pub words: Vec<String>,
    pub terminal: Terminal,
    /// Silence after it, ms.
    pub pause_after: f64,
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
const SCALES: [(f64, &str); 4] = [
    (1e12, "trillion"),
    (1e9, "billion"),
    (1e6, "million"),
    (1e3, "thousand"),
];
const ORDINAL_ONES: [&str; 20] = [
    "zeroth",
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
];
const ORDINAL_TENS: [&str; 10] = [
    "",
    "",
    "twentieth",
    "thirtieth",
    "fortieth",
    "fiftieth",
    "sixtieth",
    "seventieth",
    "eightieth",
    "ninetieth",
];

const ABBREVIATIONS: &[(&str, &str)] = &[
    ("mr", "mister"),
    ("mrs", "missus"),
    ("ms", "miz"),
    ("dr", "doctor"),
    ("prof", "professor"),
    ("st", "saint"),
    ("ave", "avenue"),
    ("blvd", "boulevard"),
    ("rd", "road"),
    ("jr", "junior"),
    ("sr", "senior"),
    ("vs", "versus"),
    ("etc", "etcetera"),
    ("jan", "january"),
    ("feb", "february"),
    ("mar", "march"),
    ("apr", "april"),
    ("jun", "june"),
    ("jul", "july"),
    ("aug", "august"),
    ("sep", "september"),
    ("sept", "september"),
    ("oct", "october"),
    ("nov", "november"),
    ("dec", "december"),
    ("mon", "monday"),
    ("tue", "tuesday"),
    ("wed", "wednesday"),
    ("thu", "thursday"),
    ("fri", "friday"),
    ("sat", "saturday"),
    ("sun", "sunday"),
    ("approx", "approximately"),
    ("dept", "department"),
    ("govt", "government"),
    ("min", "minutes"),
    ("max", "maximum"),
    ("inc", "incorporated"),
    ("ltd", "limited"),
];

const LETTER_NAMES: [&str; 26] = [
    "ay",
    "bee",
    "see",
    "dee",
    "ee",
    "ef",
    "jee",
    "aitch",
    "eye",
    "jay",
    "kay",
    "el",
    "em",
    "en",
    "oh",
    "pee",
    "cue",
    "ar",
    "ess",
    "tee",
    "you",
    "vee",
    "double you",
    "ex",
    "why",
    "zee",
];

/// Stands in for a period that does not end a sentence.
const PROTECTED_DOT: char = '\0';

struct Patterns {
    replacements: Vec<(Regex, &'static str)>,
    abbreviation: Regex,
    sentence: Regex,
    sentence_end: Regex,
    breaks: Regex,
    spaces: Regex,
    trim: Regex,
    currency: Regex,
    percent: Regex,
    time: Regex,
    ordinal: Regex,
    numeric: Regex,
    compound_split: Regex,
    mixed: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let re = |pattern: &str| Regex::new(pattern).expect("valid pattern");
        let words: Vec<&str> = ABBREVIATIONS.iter().map(|(a, _)| *a).collect();
        Patterns {
            replacements: vec![
                (re(r"(?i)(?-u:\b)e\.g\."), "for example"),
                (re(r"(?i)(?-u:\b)i\.e\."), "that is"),
                (re(r"(?i)(?-u:\b)etc\."), "etcetera"),
                (re(r"(?i)(?-u:\b)a\.m\."), "ay em"),
                (re(r"(?i)(?-u:\b)p\.m\."), "pee em"),
                (re("&"), " and "),
                (re(r"\+"), " plus "),
                (re("@"), " at "),
                (re("="), " equals "),
                (re("#"), " number "),
            ],
            abbreviation: re(&format!(r"(?i)(?-u:\b)({})\.", words.join("|"))),
            sentence: re(r"[^.!?]+[.!?]*"),
            sentence_end: re(r"[.!?]+\s*$"),
            breaks: re(r"\s*[,;:]\s+|\s+[—–-]{1,2}\s+|\s*\n\s*\n\s*"),
            spaces: re(r"\s+"),
            trim: re(r#"^[^0-9A-Za-z_$'"“”‘’-]+|[^0-9A-Za-z_%'"“”‘’-]+$"#),
            currency: re(r"^\$\s*([0-9,]+)(?:\.([0-9]{1,2}))?$"),
            percent: re(r"^([0-9,]+(?:\.[0-9]+)?)%$"),
            time: re(r"^([0-9]{1,2}):([0-9]{2})$"),
            ordinal: re(r"(?i)^([0-9,]+)(st|nd|rd|th)$"),
            numeric: re(r"^[0-9,]+(\.[0-9]+)?$"),
            compound_split: re("[-/]"),
            mixed: re(r"[0-9]+(?:\.[0-9]+)?|[A-Za-z']+"),
        }
    })
}

pub fn normalize(text: &str) -> Vec<Phrase> {
    let p = patterns();
    let mut s = text.replace("\r\n", "\n").replace('\r', "\n");
    for (re, replacement) in &p.replacements {
        s = re.replace_all(&s, *replacement).into_owned();
    }
    // Periods inside numbers are not sentence ends.
    let chars: Vec<char> = s.chars().collect();
    s = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let digit = |j: Option<usize>| {
                j.and_then(|j| chars.get(j))
                    .is_some_and(char::is_ascii_digit)
            };
            if c == '.' && digit(i.checked_sub(1)) && digit(Some(i + 1)) {
                PROTECTED_DOT
            } else {
                c
            }
        })
        .collect();
    s = p
        .abbreviation
        .replace_all(&s, |c: &regex::Captures| {
            format!("{}{PROTECTED_DOT}", &c[1])
        })
        .into_owned();

    let mut phrases = Vec::new();
    for m in p.sentence.find_iter(&s) {
        let sentence = m.as_str().trim();
        if sentence.is_empty() {
            continue;
        }
        let pause = if sentence.ends_with(['.', '!', '?']) {
            380.0
        } else {
            260.0
        };
        let without_space = sentence.trim_end();
        let terminal = if without_space.ends_with('?') {
            Terminal::Rise
        } else if without_space.ends_with(['.', '!']) {
            Terminal::Fall
        } else {
            Terminal::Level
        };
        let body = p.sentence_end.replace(sentence, "");
        let chunks: Vec<&str> = p
            .breaks
            .split(&body)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let last = i == chunks.len() - 1;
            let restored = chunk.replace(PROTECTED_DOT, ".");
            let words: Vec<String> = p
                .spaces
                .split(&restored)
                .filter(|w| !w.is_empty())
                .flat_map(expand_token)
                .collect();
            if words.is_empty() {
                continue;
            }
            phrases.push(Phrase {
                words,
                terminal: if last { terminal } else { Terminal::Level },
                pause_after: if last { pause } else { 180.0 },
            });
        }
    }
    phrases
}

fn expand_token(raw: &str) -> Vec<String> {
    let mut marker = None;
    let mut src = raw;
    while let Some(c) = src
        .chars()
        .next()
        .filter(|c| *c == '\u{1}' || *c == '\u{2}')
    {
        marker = Some(c);
        src = &src[1..];
    }
    let mut words = expand_body(src);
    if let (Some(marker), Some(first)) = (marker, words.first_mut()) {
        first.insert(0, marker);
    }
    words
}

/// JavaScript's `Number()` of digits: the empty string is 0.
fn number(digits: &str) -> f64 {
    let digits = digits.trim();
    if digits.is_empty() {
        0.0
    } else {
        digits.parse().unwrap_or(f64::NAN)
    }
}

fn expand_body(raw: &str) -> Vec<String> {
    let p = patterns();
    let stripped = p.trim.replace_all(raw, "");
    let token: String = stripped
        .chars()
        .filter(|c| !matches!(c, '"' | '“' | '”'))
        .collect();
    if token.is_empty() {
        return Vec::new();
    }
    let own = |words: Vec<&str>| words.into_iter().map(str::to_string).collect::<Vec<_>>();

    if let Some(m) = p.currency.captures(&token) {
        let dollars = number(&m[1].replace(',', ""));
        let cents = m
            .get(2)
            .map_or(0.0, |c| number(&format!("{:0<2}", c.as_str())));
        let mut out = own(number_to_words(dollars));
        out.push(if dollars == 1.0 { "dollar" } else { "dollars" }.into());
        if cents > 0.0 {
            out.extend(own(number_to_words(cents)));
            out.push(if cents == 1.0 { "cent" } else { "cents" }.into());
        }
        return out;
    }
    if let Some(m) = p.percent.captures(&token) {
        let mut out = expand_numeric(&m[1]);
        out.push("percent".into());
        return out;
    }
    if let Some(m) = p.time.captures(&token) {
        let (h, min) = (number(&m[1]), number(&m[2]));
        let mut out = own(number_to_words(h));
        if min == 0.0 {
            out.push("oclock".into());
        } else {
            if min < 10.0 {
                out.push("oh".into());
            }
            out.extend(own(number_to_words(min)));
        }
        return out;
    }
    if let Some(m) = p.ordinal.captures(&token) {
        return ordinal_to_words(number(&m[1].replace(',', "")));
    }
    if p.numeric.is_match(&token) {
        return expand_numeric(&token);
    }
    if p.compound_split.is_match(&token)
        && token
            .bytes()
            .any(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        let parts: Vec<&str> = p
            .compound_split
            .split(&token)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() > 1 {
            return parts.into_iter().flat_map(expand_token).collect();
        }
    }
    let lower = token.to_lowercase();
    let lower = lower.strip_suffix('.').unwrap_or(&lower);
    if token.bytes().all(|b| b.is_ascii_alphabetic() || b == b'.') {
        if let Some((_, expansion)) = ABBREVIATIONS.iter().find(|(a, _)| *a == lower) {
            return vec![expansion.to_string()];
        }
    }
    let bare: String = token.chars().filter(char::is_ascii_alphabetic).collect();
    if bare.len() > 1
        && bare == bare.to_ascii_uppercase()
        && (bare.len() <= 4 || !bare.contains(['A', 'E', 'I', 'O', 'U']))
    {
        return bare
            .bytes()
            .map(|b| LETTER_NAMES[usize::from(b.to_ascii_lowercase() - b'a')].to_string())
            .collect();
    }
    if token.bytes().any(|b| b.is_ascii_digit()) {
        let parts: Vec<&str> = p.mixed.find_iter(&token).map(|m| m.as_str()).collect();
        if parts.len() > 1 {
            return parts.into_iter().flat_map(expand_token).collect();
        }
    }
    vec![token.to_lowercase()]
}

fn expand_numeric(token: &str) -> Vec<String> {
    let clean = token.replace(',', "");
    let own = |words: Vec<&str>| words.into_iter().map(str::to_string).collect::<Vec<_>>();
    if let Some((whole, fraction)) = clean.split_once('.') {
        let fraction = fraction.split('.').next().unwrap_or("");
        let mut out = own(number_to_words(number(whole)));
        out.push("point".into());
        for d in fraction.bytes() {
            out.push(ONES[usize::from(d - b'0')].into());
        }
        return out;
    }
    let n = number(&clean);
    if clean.len() == 4 && (1100.0..=2099.0).contains(&n) && !clean.starts_with('0') {
        let (hi, lo) = ((n / 100.0).floor(), n % 100.0);
        let mut out = own(number_to_words(hi));
        if lo == 0.0 {
            out.push("hundred".into());
        } else {
            if lo < 10.0 {
                out.push("oh".into());
            }
            out.extend(own(number_to_words(lo)));
        }
        return out;
    }
    own(number_to_words(n))
}

pub fn number_to_words(n: f64) -> Vec<&'static str> {
    if !n.is_finite() {
        return vec!["not", "a", "number"];
    }
    if n < 0.0 {
        let mut out = vec!["minus"];
        out.extend(number_to_words(-n));
        return out;
    }
    let n = n.floor();
    if n < 20.0 {
        return vec![ONES[n as usize]];
    }
    if n < 100.0 {
        let t = TENS[(n / 10.0).floor() as usize];
        let r = n % 10.0;
        return if r == 0.0 {
            vec![t]
        } else {
            vec![t, ONES[r as usize]]
        };
    }
    if n < 1000.0 {
        let mut out = vec![ONES[(n / 100.0).floor() as usize], "hundred"];
        let r = n % 100.0;
        if r > 0.0 {
            out.extend(number_to_words(r));
        }
        return out;
    }
    for (value, name) in SCALES {
        if n >= value {
            let mut out = number_to_words((n / value).floor());
            out.push(name);
            let r = n % value;
            if r > 0.0 {
                out.extend(number_to_words(r));
            }
            return out;
        }
    }
    unreachable!("every number of 1000 or more has a scale")
}

fn ordinal_to_words(n: f64) -> Vec<String> {
    if (0.0..20.0).contains(&n) {
        return vec![ORDINAL_ONES[n.floor() as usize].into()];
    }
    if (0.0..100.0).contains(&n) && n % 10.0 == 0.0 {
        return vec![ORDINAL_TENS[(n / 10.0).floor() as usize].into()];
    }
    let mut words: Vec<String> = number_to_words(n).into_iter().map(str::to_string).collect();
    if let Some(last) = words.last_mut() {
        *last = match ONES.iter().position(|w| w == last) {
            Some(i) => ORDINAL_ONES[i].into(),
            None => match TENS.iter().position(|w| w == last) {
                Some(i) => ORDINAL_TENS[i].into(),
                None => format!("{last}th"),
            },
        };
    }
    words
}
