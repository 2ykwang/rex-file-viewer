#!/usr/bin/env python3
"""Prints the licenses of the code that is built into the program, as Markdown."""

import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

TARGETS = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-musl",
]
LICENSE_FILE = re.compile(r"^((un)?licen[cs]e|copying|copyright)", re.IGNORECASE)
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial
portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT
LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN
NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def output_of(*command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


def built_in():
    """The names and versions of the crates that end up in the program."""
    names = set()
    for target in TARGETS:
        tree = ["cargo", "tree", "--locked", "--edges=normal,no-proc-macro", "--prefix=none"]
        names.update(output_of(*tree, "--format={p}", f"--target={target}").splitlines())
    # A line can end in a path or in "(*)".
    return {tuple(name.split()[:2]) for name in names if name}


def files_of(folder):
    files = [path for path in folder.iterdir() if LICENSE_FILE.match(path.name) and path.is_file()]
    # Where there's a choice, MIT has the shortest text.
    return [path for path in files if "mit" in path.name.lower()][:1] or files


def main():
    metadata = json.loads(output_of("cargo", "metadata", "--format-version=1", "--locked"))
    used = built_in()
    root = metadata["resolve"]["root"]
    names_of = defaultdict(list)
    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        if package["id"] == root or (package["name"], f"v{package['version']}") not in used:
            continue
        folder = Path(package["manifest_path"]).parent
        texts = [path.read_text(errors="replace").strip() for path in files_of(folder)]
        if package["name"] == "onig_sys":
            texts.append((folder / "oniguruma/COPYING").read_text().strip())
        if not texts:
            if "MIT" not in package["license"]:
                sys.exit(f"{package['name']} has no license file")
            authors = ", ".join(package["authors"]) or f"the authors of {package['name']}"
            texts = [f"Copyright (c) {authors}\n\n{MIT}"]
        for text in texts:
            names_of[text].append(f"{package['name']} {package['version']}")
    print("# Third-party licenses\n\nThe program has code of these projects built in.")
    for text, names in sorted(names_of.items(), key=lambda item: item[1]):
        print(f"\n## {', '.join(names)}\n\n```text\n{text}\n```")
    print("\n# Syntaxes and color themes\n")
    print(output_of("cargo", "run", "--quiet", "--locked", "--example=syntax-licenses").strip())


if __name__ == "__main__":
    main()
