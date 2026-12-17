//! Restores how numbers were said.
//!
//! The main recognizer writes "one two three" and "one hundred twenty
//! three" both as "123", so a voice reading its text can say something the
//! speaker did not. A second recognizer that only writes words tells which
//! it was. Its reading is used only if it spells the same digits.

/// Replaces the numbers in `text` with the words in `verbatim` (the same
/// speech, recognized without digits) that stand for them.
pub fn as_said(text: &str, verbatim: &str) -> String {
    let words: Vec<String> = verbatim
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect();
    let mut from = 0;
    let mut out = String::with_capacity(text.len() + 32);
    for (index, token) in text.split_whitespace().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let Some((before, number, after)) = split_number(token) else {
            out.push_str(token);
            continue;
        };
        match find_reading(number, &words[from..]) {
            Some((start, end)) => {
                if !before.is_empty() {
                    out.push_str(before);
                    if before.ends_with(char::is_alphanumeric) {
                        out.push(' ');
                    }
                }
                let spoken: Vec<&str> = words[from + start..from + end]
                    .iter()
                    .map(|word| heard_as(word))
                    .collect();
                out.push_str(&spoken.join(" "));
                if after.starts_with(char::is_alphabetic) && !is_ordinal_ending(after) {
                    out.push(' ');
                }
                out.push_str(strip_ordinal(after));
                from += end;
            }
            None => out.push_str(token),
        }
    }
    out
}

/// Splits `costs$5.99,` into `costs`, `$5.99` and `,`.
fn split_number(token: &str) -> Option<(&str, &str, &str)> {
    let first = token.find(|c: char| c.is_ascii_digit())?;
    let start = match token[..first].chars().next_back() {
        Some(sign @ ('$' | '£' | '€')) => first - sign.len_utf8(),
        _ => first,
    };
    let mut end = first;
    let bytes = token.as_bytes();
    while end < bytes.len() {
        let joins = matches!(bytes[end], b'.' | b',' | b':' | b'-')
            && bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
        if bytes[end].is_ascii_digit() || joins {
            end += 1;
        } else {
            break;
        }
    }
    if bytes.get(end) == Some(&b'%') {
        end += 1;
    }
    Some((&token[..start], &token[start..end], &token[end..]))
}

fn is_ordinal_ending(text: &str) -> bool {
    strip_ordinal(text).len() < text.len()
}

fn strip_ordinal(text: &str) -> &str {
    ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|ending| text.strip_prefix(ending))
        .filter(|rest| !rest.starts_with(char::is_alphanumeric))
        .unwrap_or(text)
}

/// The first run of words that spells `number`, as long as possible.
fn find_reading(number: &str, words: &[String]) -> Option<(usize, usize)> {
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    let units: &[&str] = match number.chars().last() {
        Some('%') => &["percent", "per", "cent"],
        _ if number.starts_with(['$', '£', '€']) => {
            &["dollars", "dollar", "cents", "bucks", "pounds", "euros"]
        }
        _ => &[],
    };
    let usable = |word: &str| is_number_word(word) || units.contains(&word);
    for start in 0..words.len() {
        if !is_number_word(&words[start]) || matches!(words[start].as_str(), "and" | "point") {
            continue;
        }
        let run = words[start..].iter().take_while(|w| usable(w)).count();
        // "a" counts only as in "a hundred".
        let longest = (1..=run).rev().find(|&length| {
            let reading = &words[start..start + length];
            let last = reading[length - 1].as_str();
            !matches!(last, "and" | "a" | "point") && spelled_digits(reading) == digits
        });
        if let Some(length) = longest {
            return Some((start, start + length));
        }
    }
    None
}

/// Words that sound like numbers, as numbers.
fn heard_as(word: &str) -> &str {
    match word {
        "to" | "too" => "two",
        "for" => "four",
        "won" => "one",
        "ate" => "eight",
        "o" => "oh",
        _ => word,
    }
}

#[derive(Clone, Copy)]
enum Part {
    /// 0 to 19.
    Small(u64),
    /// 20, 30 … 90.
    Tens(u64),
    Hundred,
    /// Thousand and up.
    Scale(u64),
    /// Joins or separates without a value.
    Filler,
}

fn part(word: &str) -> Option<Part> {
    use Part::{Filler, Hundred, Scale, Small, Tens};
    Some(match heard_as(word) {
        "zero" | "oh" => Small(0),
        "one" | "first" => Small(1),
        "two" | "second" => Small(2),
        "three" | "third" => Small(3),
        "four" | "fourth" => Small(4),
        "five" | "fifth" => Small(5),
        "six" | "sixth" => Small(6),
        "seven" | "seventh" => Small(7),
        "eight" | "eighth" => Small(8),
        "nine" | "ninth" => Small(9),
        "ten" | "tenth" => Small(10),
        "eleven" | "eleventh" => Small(11),
        "twelve" | "twelfth" => Small(12),
        "thirteen" | "thirteenth" => Small(13),
        "fourteen" | "fourteenth" => Small(14),
        "fifteen" | "fifteenth" => Small(15),
        "sixteen" | "sixteenth" => Small(16),
        "seventeen" | "seventeenth" => Small(17),
        "eighteen" | "eighteenth" => Small(18),
        "nineteen" | "nineteenth" => Small(19),
        "twenty" | "twentieth" => Tens(20),
        "thirty" | "thirtieth" => Tens(30),
        "forty" | "fortieth" => Tens(40),
        "fifty" | "fiftieth" => Tens(50),
        "sixty" | "sixtieth" => Tens(60),
        "seventy" | "seventieth" => Tens(70),
        "eighty" | "eightieth" => Tens(80),
        "ninety" | "ninetieth" => Tens(90),
        "hundred" | "hundredth" => Hundred,
        "thousand" | "thousandth" => Scale(1_000),
        "million" | "millionth" => Scale(1_000_000),
        "and" | "a" | "point" => Filler,
        _ => return None,
    })
}

fn is_number_word(word: &str) -> bool {
    part(word).is_some()
}

/// The digits a run of number words would be written with: both "twenty
/// twenty six" and "two thousand twenty six" give "2026".
fn spelled_digits(words: &[String]) -> String {
    let mut out = String::new();
    // Thousands so far, and the part below them.
    let mut high: Option<u64> = None;
    let mut low: Option<u64> = None;
    let finish = |high: &mut Option<u64>, low: &mut Option<u64>, out: &mut String| {
        if high.is_some() || low.is_some() {
            out.push_str(&(high.take().unwrap_or(0) + low.take().unwrap_or(0)).to_string());
        }
    };
    for word in words {
        match part(word) {
            Some(Part::Small(value)) => match low {
                Some(sum) if value > 0 && value < 10 && sum % 100 >= 20 && sum % 10 == 0 => {
                    low = Some(sum + value);
                }
                Some(sum) if value > 0 && sum >= 100 && sum % 100 == 0 => low = Some(sum + value),
                None if high.is_some() && value > 0 => low = Some(value),
                _ => {
                    finish(&mut high, &mut low, &mut out);
                    low = Some(value);
                }
            },
            Some(Part::Tens(value)) => match low {
                Some(sum) if sum >= 100 && sum % 100 == 0 => low = Some(sum + value),
                None => low = Some(value),
                _ => {
                    finish(&mut high, &mut low, &mut out);
                    low = Some(value);
                }
            },
            Some(Part::Hundred) => low = Some(low.unwrap_or(1).saturating_mul(100)),
            Some(Part::Scale(scale)) => {
                let value = low.take().unwrap_or(1).saturating_mul(scale);
                high = Some(high.unwrap_or(0).saturating_add(value));
            }
            Some(Part::Filler) if word == "point" => finish(&mut high, &mut low, &mut out),
            _ => {}
        }
    }
    finish(&mut high, &mut low, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_come_back_as_they_were_said() {
        for (text, verbatim, said) in [
            ("123", "one two three", "one two three"),
            (
                "123.",
                "one hundred twenty three",
                "one hundred twenty three.",
            ),
            (
                "Testing 12345",
                "testing one two three four five",
                "Testing one two three four five",
            ),
            (
                "It was 2026.",
                "it was twenty twenty six",
                "It was twenty twenty six.",
            ),
            (
                "It was 2026.",
                "it was two thousand and twenty six",
                "It was two thousand and twenty six.",
            ),
            (
                "That costs$5.99.",
                "that cost five ninety nine",
                "That costs five ninety nine.",
            ),
            (
                "It is $5, ok?",
                "it is five dollars ok",
                "It is five dollars, ok?",
            ),
            (
                "died at 10%.",
                "died at ten per cent",
                "died at ten per cent.",
            ),
            ("the 21st of", "the twenty first of", "the twenty first of"),
            ("room 404", "room four o four", "room four oh four"),
            ("3, 2, 1, go", "three to one go", "three, two, one, go"),
            (
                "like 144 frames",
                "like a hundred and forty four frames",
                "like a hundred and forty four frames",
            ),
            (
                "at 3:30 and 4",
                "at three thirty and four",
                "at three thirty and four",
            ),
            ("2.5 GHz", "two point five giga hurts", "two point five GHz"),
            (
                "1,250 people",
                "twelve hundred fifty people",
                "twelve hundred fifty people",
            ),
            ("100", "a hundred", "a hundred"),
            ("60fps", "sixty f p s", "sixty fps"),
        ] {
            assert_eq!(as_said(text, verbatim), said);
        }
    }

    #[test]
    fn a_reading_that_does_not_fit_is_ignored() {
        assert_eq!(
            as_said("I have 15 of 20", "i have fifty of twenty"),
            "I have 15 of twenty"
        );
        assert_eq!(as_said("123", ""), "123");
        assert_eq!(as_said("no numbers", "one two"), "no numbers");
    }
}
