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
# Licences from the repositories of libraries that are published without them.
LEFT_OUT = Path(__file__).parent / "licences"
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


def texts(package):
    folder = Path(package["manifest_path"]).parent
    files = sorted(path for path in folder.iterdir() if LICENCE_FILE.match(path.name))
    if not files:
        files = [LEFT_OUT / f"{package['name']}.txt"]
    return [path.read_text(errors="replace").strip() for path in files if path.is_file()]


def write(packages):
    """Prints their names, and then every licence that comes with them once."""
    names, users = [], {}
    for package in packages:
        name = f"{package['name']} {package['version']}"
        licence = package["license"]
        names.append(f"{name}\n    {licence}\n    {package['repository'] or ''}")
        found = texts(package)
        # The text of the Apache License is part of every system that this is for.
        if not found and "Apache-2.0" not in licence:
            sys.exit(f"{name} comes without its licence")
        for text in found:
            # Many differ only in how their lines are broken.
            users.setdefault(" ".join(text.split()), (text, []))[1].append(name)
    print("\n".join(names))
    for text, names in sorted(users.values(), key=lambda entry: entry[1]):
        print(f"\n{LINE}\nFrom {', '.join(names)}:\n\n{text}")


def main():
    target, = sys.argv[1:]
    print(HEAD)
    write(libraries(target))


if __name__ == "__main__":
    main()
