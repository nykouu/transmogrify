#!/usr/bin/env python3
"""Makes crates/transmogrify-core/data/lexicon-wiktionary.txt: words that the
downloaded ZipVoice dictionary (lexicon-en-us.txt) and lexicon-extra.txt lack,
with their American pronunciations from Wiktionary, rewritten in the
dictionary's own sounds (espeak-ng's way of writing them).

    scripts/wiktionary-lexicon.py kaikki.org-dictionary-English.jsonl.gz \
        ~/.local/share/transmogrify/models/lexicon-en-us.txt

The first file is the English extract from https://kaikki.org (Wiktextract).
Wiktionary is CC BY-SA 4.0, and so is the result; see THIRD_PARTY_NOTICES.md.

Pronunciations marked as American come first. One with no accent named is
used for words with none, unless it looks British: long vowels, ɒ, əʊ, ɪə,
or an r that is written but not said.
"""

import gzip
import json
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
EXTRA = REPO / "crates/transmogrify-core/data/lexicon-extra.txt"
OUTPUT = REPO / "crates/transmogrify-core/data/lexicon-wiktionary.txt"

HEADER = """\
# Words missing from lexicon-en-us.txt and lexicon-extra.txt, with their American
# pronunciations from Wiktionary (https://en.wiktionary.org), via the kaikki.org extract,
# rewritten in the dictionary's sounds by scripts/wiktionary-lexicon.py.
# Licensed under CC BY-SA 4.0 (https://creativecommons.org/licenses/by-sa/4.0/).
"""

AMERICAN = {"General-American", "US", "GA"}
BRITISH = re.compile("ː|ɒ|əʊ|ɪə|eə|ʊə|ɛə|ɐʊ")
WORD = re.compile(r"[A-Za-z][A-Za-z']*[A-Za-z]")

# The sounds the downloaded dictionary uses; others are not English.
SOUNDS = set("ˈˌːabdefhijklmnopstuvwxzæðŋɐɑɔəɚɛɜɡɪɹɾʃʊʌʒʔθᵻ\u0329")
VOWELS = set("aeiouæɑɐɒɔəɚɛɜɝɪʊʌᵻoø")
V = "aeiouæɑɐɔəɚɛɜɪʊʌᵻ"
# Syllable breaks, ties, aspiration and other detail the dictionary leaves out.
DROP = set(".‿̯͜͡ʰ̃̚ˑ̥̝̞̠̟̪̬̊̈ˀ̆̽ʷ̹̰ˠ-")
SYLLABIC = "\u0329"


def convert(ipa):
    """Wiktionary's /phonemic/ IPA → space-separated sounds, or None."""
    if not (ipa.startswith("/") and ipa.endswith("/")) or ipa.count("/") != 2:
        return None
    s = ipa[1:-1]
    if not s or any(c in s for c in ",~…| "):
        return None
    # Sounds some leave out are left out.
    s = re.sub(r"\([^)]*\)", "", s)
    if "(" in s or ")" in s:
        return None
    s = "".join(c for c in s if c not in DROP).replace("\u030d", SYLLABIC)
    # A plain a is the a of "father"; aɪ and aʊ stay.
    s = re.sub(r"a(?![ɪʊː])", "ɑ", s)
    for a, b in [("ɹ" + SYLLABIC, "ɚ"), ("ɫ", "l"), ("r", "ɹ"), ("ʍ", "w"),
                 ("ɝ", "ɜː"), ("g", "ɡ"), ("ä", "a"), ("ɨ", "ᵻ"), ("ɘ", "ᵻ"),
                 ("ɵ", "o"), ("ʉ", "uː"), ("ɒ", "ɑː"),
                 ("l" + SYLLABIC, "əl"), ("m" + SYLLABIC, "əm")]:
        s = s.replace(a, b)
    # espeak keeps a syllabic n only after a glottal stop ("button").
    s = re.sub("(?<!ʔ)n" + SYLLABIC, "ən", s)
    if SYLLABIC in s.replace("ʔn" + SYLLABIC, ""):
        return None
    if "ˈ" not in s and "ˌ" not in s:
        s = "ˈ" + s

    # Long vowels, as espeak writes them.
    out = []
    stressed = False
    for i, c in enumerate(s):
        nxt = s[i + 1] if i + 1 < len(s) else ""
        if c in "ˈˌ":
            stressed = True
        out.append(c)
        if nxt != "ː":
            if c in "ɑɜ":
                out.append("ː")
            elif c == "u" and (len(out) < 2 or out[-2] != "ʊ"):
                out.append("ː")
            elif c == "ɔ" and nxt != "ɪ":
                if nxt == "ɹ":
                    out[-1] = "o"
                out.append("ː")
            elif c == "i" and stressed and nxt:
                out.append("ː")
        if c in VOWELS and nxt not in VOWELS and nxt != "ː":
            stressed = False
    s = "".join(out).replace("ːː", "ː")

    s = s.replace("iːŋ", "ɪŋ")
    s = re.sub(r"o(?=ɹ)", "oː", s).replace("oːː", "oː")
    s = re.sub(f"ɜː(?=[{V}])", "ɜːɹ", s)
    s = re.sub(f"əɹ(?=[{V}])", "ɚɹ", s)
    s = re.sub(r"(?<![aeoɔ])ɪ([dz])$", r"ᵻ\1", s)
    s = re.sub(f"əɹ(?![{V}])", "ɚ", s)
    # The last vowel of "happy" is i, not the British ɪ.
    s = re.sub("(?<![aeoɔ])ɪ$", "i", s)
    s = re.sub(f"ɜːɹ(?![{V}])", "ɜː", s)
    # The American flap: t between vowels, before an unstressed one.
    s = re.sub(f"(?<=[{V}ːɹ])t(?=[{V}ɚ])", "ɾ", s)
    # Stressed, the vowel of "but" is ʌ.
    s = re.sub(f"([ˈˌ][^{V}]*)ə", r"\1ʌ", s)

    # Stress goes before the vowel, after the consonants that start the
    # syllable.
    sounds = []
    pending = None
    for c in s:
        if c in "ˈˌ":
            if pending:
                return None
            pending = c
            continue
        if pending and c in VOWELS:
            sounds.append(pending)
            pending = None
        sounds.append(c)
    if pending or not any(c in VOWELS for c in sounds):
        return None
    if any(c not in SOUNDS for c in sounds):
        return None
    return " ".join(sounds)


def known_words(*paths):
    words = set()
    for path in paths:
        for line in open(path, encoding="utf-8"):
            if "||" in line and not line.startswith("#"):
                word = line.split("||")[0].strip()
                if " " not in word:
                    words.add(word.lower())
    return words


def main(extract, lexicon):
    known = known_words(lexicon, EXTRA)
    american, plain = {}, {}
    with gzip.open(extract, "rt", encoding="utf-8") as lines:
        for line in lines:
            entry = json.loads(line)
            word = entry.get("word", "")
            if entry.get("lang_code") != "en" or not WORD.fullmatch(word):
                continue
            word = word.lower()
            if word in known:
                continue
            for sound in entry.get("sounds", []):
                ipa = sound.get("ipa")
                if not ipa:
                    continue
                tags = set(sound.get("tags", []))
                if tags & AMERICAN:
                    american.setdefault(word, []).append(ipa)
                elif not tags and not BRITISH.search(ipa):
                    # Not "car" said without its r.
                    if re.search("[aeiouy]r", word) and not re.search("[ɹrɚɝɾ]", ipa):
                        continue
                    plain.setdefault(word, []).append(ipa)
    words = {}
    for found in (american, plain):
        for word, ipas in found.items():
            if word in words:
                continue
            for ipa in ipas:
                sounds = convert(ipa)
                if sounds:
                    words[word] = sounds
                    break
    with open(OUTPUT, "w", encoding="utf-8") as out:
        out.write(HEADER)
        for word in sorted(words):
            out.write(f"{word} || {words[word]}\n")
    print(f"{len(words)} words in {OUTPUT}")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
