#!/usr/bin/env python3
"""Writes po/transmogrify.pot from the strings passed to tr("…") (and the
core library's label("…")) in the files
listed in po/POTFILES.in, and from the desktop entry and metainfo.

    po/extract.py           write the template
    po/extract.py --check   fail if the template is out of date

xgettext does not read Rust before gettext 0.24, so the Rust strings are
read here; a comment starting "Translators:" just before a string is passed
on. The desktop entry and metainfo go through xgettext itself.
"""

import re
import subprocess
import sys
import tempfile
from pathlib import Path

PO = Path(__file__).resolve().parent
ROOT = PO.parent
POT = PO / "transmogrify.pot"
DATA = [
    "data/io.github.nykouu.Transmogrify.desktop",
    "data/io.github.nykouu.Transmogrify.metainfo.xml",
]

HEADER = '''# Translations of Transmogrify.
# This file is distributed under the same license as Transmogrify (GPL-3.0-or-later).
msgid ""
msgstr ""
"Project-Id-Version: transmogrify\\n"
"Report-Msgid-Bugs-To: https://github.com/nykouu/transmogrify/issues\\n"
"MIME-Version: 1.0\\n"
"Content-Type: text/plain; charset=UTF-8\\n"
"Content-Transfer-Encoding: 8bit\\n"
'''

ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}


def rust_string(text, start):
    """The value of the Rust string literal starting at text[start] (a
    quote), and where it ends."""
    out = []
    i = start + 1
    while True:
        c = text[i]
        if c == '"':
            return "".join(out), i + 1
        if c == "\\":
            nxt = text[i + 1]
            if nxt == "\n":
                # A line continuation skips the newline and the indentation.
                i += 2
                while text[i] in " \t\n\r":
                    i += 1
                continue
            if nxt == "u":
                end = text.index("}", i)
                out.append(chr(int(text[i + 3:end], 16)))
                i = end + 1
                continue
            if nxt == "x":
                out.append(chr(int(text[i + 2:i + 4], 16)))
                i += 4
                continue
            out.append(ESCAPES[nxt])
            i += 2
            continue
        out.append(c)
        i += 1


# tr("…") in the app; label("…") marks the core library's filter names.
CALL = re.compile(r'\b(?:tr|label)\(\s*"')
COMMENT = re.compile(r"//\s*(Translators:.*)$")


def rust_strings(path):
    """(msgid, comment, line) for each tr("…") in the file."""
    text = path.read_text(encoding="utf-8")
    lines = text.split("\n")
    found = []
    for match in CALL.finditer(text):
        start = match.end() - 1
        value, end = rust_string(text, start)
        # Only plain literals: tr("…") on its own, not tr("…" + …).
        rest = text[end:].lstrip()
        if not value or not (rest.startswith(")") or rest.startswith(",")):
            continue
        line = text.count("\n", 0, start) + 1
        comment = None
        for back in range(line - 2, max(line - 6, -1), -1):
            m = COMMENT.search(lines[back])
            if m:
                comment = m.group(1)
                # A comment over several lines.
                more = []
                for after in range(back + 1, line - 1):
                    cont = re.match(r"\s*//\s?(.*)$", lines[after])
                    if not cont:
                        break
                    more.append(cont.group(1))
                comment = " ".join([comment] + more)
                break
        found.append((value, comment, line))
    return found


def quote(text):
    text = text.replace("\\", "\\\\").replace('"', '\\"').replace("\t", "\\t")
    if "\n" not in text:
        return f'"{text}"'
    parts = text.split("\n")
    pieces = [p + "\\n" for p in parts[:-1]] + ([parts[-1]] if parts[-1] else [])
    return '""\n' + "\n".join(f'"{p}"' for p in pieces)


def rust_template():
    entries = {}
    order = []
    files = [
        line.strip()
        for line in (PO / "POTFILES.in").read_text().splitlines()
        if line.strip() and not line.startswith("#")
    ]
    for name in files:
        for value, comment, line in rust_strings(ROOT / name):
            if value not in entries:
                entries[value] = {"refs": [], "comments": []}
                order.append(value)
            entries[value]["refs"].append(f"{name}:{line}")
            if comment and comment not in entries[value]["comments"]:
                entries[value]["comments"].append(comment)
    out = []
    for value in order:
        entry = entries[value]
        for comment in entry["comments"]:
            out.append(f"#. {comment}")
        out.append("#: " + " ".join(entry["refs"]))
        out.append(f"msgid {quote(value)}")
        out.append('msgstr ""')
        out.append("")
    return "\n".join(out)


def template():
    """Both parts, with a string found in both (the app's name) once."""
    with tempfile.TemporaryDirectory() as tmp:
        rust = Path(tmp) / "rust.pot"
        rust.write_text(HEADER + "\n" + rust_template(), encoding="utf-8")
        data = Path(tmp) / "data.pot"
        # The metainfo with rules of our own: an installed AppStream
        # brings rules that would pick other parts of it.
        for source, more in ((DATA[0], []), (DATA[1], ["--its=po/metainfo.its", "--join-existing"])):
            subprocess.run(
                ["xgettext", "--from-code=UTF-8", "--no-wrap", "--add-comments=Translators",
                 "--package-name=transmogrify", *more, "-o", str(data), source],
                cwd=ROOT, check=True, stderr=subprocess.DEVNULL,
            )
        both = Path(tmp) / "both.pot"
        subprocess.run(
            ["msgcat", "--use-first", "--no-wrap", "--sort-by-file", "--add-location=file", "-o", str(both),
             str(rust), str(data)],
            check=True,
        )
        return both.read_text(encoding="utf-8")


def main():
    text = template()
    if "--check" in sys.argv:
        if not POT.exists() or POT.read_text(encoding="utf-8") != text:
            sys.exit("po/transmogrify.pot is out of date: run po/extract.py")
        return
    POT.write_text(text, encoding="utf-8")
    count = text.count("\nmsgid ") - 1
    print(f"{count} strings in {POT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
