#!/usr/bin/env python3
"""Writes down who made the parts of the program, and under which licences."""

import json
import re
import subprocess
import sys
from pathlib import Path

HEAD = """\
The program sayw contains the works below. Where a license lets us choose, and one of the
choices is the Apache License, Version 2.0, we use that one. On Debian and Ubuntu, its full
text is in /usr/share/common-licenses/Apache-2.0
"""
LICENCE_FILE = re.compile(r"^(licen[sc]e|copying|copyright|notice|unlicense)", re.IGNORECASE)
LINE = "=" * 78


def libraries(target):
    """Every library that ends up in the program for this kind of processor."""
    command = ["cargo", "metadata", "--format-version=1", "--locked", f"--filter-platform={target}"]
    metadata = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
    packages = {package["id"]: package for package in metadata["packages"]}
    needs = {node["id"]: node["deps"] for node in metadata["resolve"]["nodes"]}
    found = set()
    todo = [package["id"] for package in packages.values() if package["name"] == "sayw"]
    while todo:
        package = todo.pop()
        if package in found:
            continue
        found.add(package)
        todo += [
            need["pkg"] for need in needs[package]
            # Tools that only help to build or test have a kind.
            if any(kind["kind"] is None for kind in need["dep_kinds"])
        ]
    from_others = [packages[package] for package in found if packages[package]["source"]]
    return sorted(from_others, key=lambda package: (package["name"], package["version"]))


def texts(folder):
    files = sorted(path for path in folder.iterdir() if LICENCE_FILE.match(path.name))
    return [path.read_text(errors="replace").strip() for path in files if path.is_file()]


def main():
    target, = sys.argv[1:]
    names, users = [], {}
    for package in libraries(target):
        name = f"{package['name']} {package['version']}"
        licence = package["license"]
        names.append(f"{name}\n    {licence}\n    {package['repository'] or ''}")
        found = texts(Path(package["manifest_path"]).parent)
        # The text of the Apache License is part of every system that this is for.
        if not found and "Apache-2.0" not in licence:
            sys.exit(f"{name} comes without its licence")
        for text in found:
            # Many differ only in how their lines are broken.
            users.setdefault(" ".join(text.split()), (text, []))[1].append(name)
    print(HEAD)
    print("\n".join(names))
    for text, names in sorted(users.values(), key=lambda entry: entry[1]):
        print(f"\n{LINE}\nFrom {', '.join(names)}:\n\n{text}")


main()
