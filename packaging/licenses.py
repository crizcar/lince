#!/usr/bin/env python3
"""Prints the licenses of the libraries that go into lince for one system.

    python3 packaging/licenses.py x86_64-unknown-linux-musl > THIRD-PARTY-LICENSES.txt

Reads what `cargo` downloaded, so the list is always the one being built.
Fails if a library comes without a license text.
"""

import json
import pathlib
import re
import subprocess
import sys

RULE = "=" * 78
THIN = "-" * 78
# What lince picks where a library offers a choice, best first.
PREFERRED = ["MIT", "Apache-2.0", "Zlib", "BSD-3-Clause", "Unlicense"]


MIT = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""

# Repositories whose packages leave the license out: the text they publish.
LEFT_OUT = {
    "https://github.com/madsmtm/objc2": "Copyright 2026 Mads Marquart\n\n" + MIT,
    "https://github.com/harfbuzz/harfrust": (
        pathlib.Path(__file__).parent / "licenses" / "harfrust.txt"
    ).read_text(encoding="utf-8").strip(),
}


def cargo(*args):
    return subprocess.run(
        ["cargo", *args], check=True, stdout=subprocess.PIPE, encoding="utf-8"
    ).stdout


def shipped(target):
    """`name version` of every library linked into the program."""
    out = cargo(
        "tree", "-p", "lince", "--target", target, "--edges", "normal,no-proc-macro",
        "--prefix", "none", "--format", "{p}", "--locked",
    )
    # Our own crates show a path after the version.
    ours = re.compile(r"\((/|[A-Z]:)")
    return {tuple(line.split()[:2]) for line in out.splitlines() if line and not ours.search(line)}


def texts(folder):
    """License files of a library, those of the preferred license if it has several."""
    found = sorted(
        p for p in folder.iterdir()
        if p.is_file() and re.match(r"(?i)(licen[cs]e|copying|unlicense|notice)", p.name)
    )
    for name in PREFERRED:
        word = name.split("-")[0].lower()
        chosen = [p for p in found if word in p.name.lower()]
        if chosen:
            return chosen + [p for p in found if p.name.lower().startswith("notice")]
    return found


def main():
    target = sys.argv[1]
    packages = {
        (p["name"], "v" + p["version"]): p
        for p in json.loads(cargo("metadata", "--format-version", "1", "--locked"))["packages"]
    }
    groups, missing = {}, []
    for key in sorted(shipped(target)):
        p = packages[key]
        files = texts(pathlib.Path(p["manifest_path"]).parent)
        title = f'{p["name"]} {p["version"]} ({p["license"]}) {p["repository"] or ""}'.rstrip()
        if not files and p["repository"] in LEFT_OUT and "MIT" in p["license"]:
            groups.setdefault(LEFT_OUT[p["repository"]], []).append(title)
            continue
        if not files:
            missing.append(title)
            continue
        text = "\n\n".join(
            f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
            for f in files
        )
        groups.setdefault(text, []).append(title)
    # Not packages, but part of the program all the same.
    std = "Copyright (c) The Rust Project Contributors\n\n" + MIT
    groups[std] = ["Rust standard library (MIT OR Apache-2.0) https://github.com/rust-lang/rust"]
    if target.endswith("-musl"):
        musl = "Copyright (c) 2005-2020 Rich Felker, et al.\n\n" + MIT
        groups[musl] = ["musl (MIT) https://musl.libc.org"]
    if missing:
        sys.exit("no license text for:\n" + "\n".join(missing))
    out = [
        "lince includes the libraries below, each under its own license. Where a",
        "library offers a choice that includes MIT, lince uses it under MIT.",
        "",
        "nucleo-matcher is under the Mozilla Public License 2.0 and is used unmodified;",
        "its source code is at https://crates.io/crates/nucleo-matcher",
    ]
    for text, titles in sorted(groups.items(), key=lambda g: g[1][0]):
        out += ["", RULE, *titles, THIN, text]
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    print("\n".join(out))


if __name__ == "__main__":
    main()
