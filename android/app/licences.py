#!/usr/bin/env python3
"""Writes down who made the parts of the app, and under which licences.

Usage: android/app/licences.py TARGET... > licences.txt
"""

import html.parser
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "packaging"))
# It would leave a folder there.
sys.dont_write_bytecode = True
import licences  # noqa: E402

HEAD = """\
ServerAnythingYouWant is licensed under the Apache License, Version 2.0. The full text comes
first. After it are the works of others that the app contains. Where a license lets us
choose, and one of the choices is the Apache License, Version 2.0, we use that one.
"""
KOTLIN = """\
kotlin-stdlib
    Apache-2.0
    https://github.com/JetBrains/kotlin
    Copyright 2010-2026 JetBrains s.r.o. and Kotlin Programming Language contributors.
"""


class Text(html.parser.HTMLParser):
    """The text of a page, without its style."""

    BLOCKS = {"h1", "h2", "h3", "h4", "li", "p", "pre", "div", "tr"}

    def __init__(self):
        super().__init__()
        self.parts = []
        self.is_hidden = False

    def handle_starttag(self, tag, attributes):
        self.is_hidden = tag in ("style", "script")
        if tag in self.BLOCKS:
            self.parts.append("\n")

    def handle_endtag(self, tag):
        self.is_hidden = False

    def handle_data(self, data):
        if not self.is_hidden:
            self.parts.append(data)


def rust_library():
    """The licences of Rust's own library, which is a part of every program."""
    folder = subprocess.run(["rustc", "--print", "sysroot"], check=True, capture_output=True, text=True)
    page = Path(folder.stdout.strip()) / "share/doc/rust/COPYRIGHT-library.html"
    text = Text()
    text.feed(page.read_text())
    lines = [line.rstrip() for line in "".join(text.parts).splitlines()]
    return re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip()


def main():
    packages = {}
    for target in sys.argv[1:]:
        for package in licences.libraries(target):
            packages[package["name"], package["version"]] = package
    if not packages:
        sys.exit(__doc__)
    print(HEAD)
    print((ROOT / "LICENSE").read_text())
    print(licences.LINE)
    print(KOTLIN)
    licences.write([packages[key] for key in sorted(packages)])
    print(f"\n{licences.LINE}")
    print(rust_library())


if __name__ == "__main__":
    main()
