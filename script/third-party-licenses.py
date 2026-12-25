"""Writes the licenses of every library in the released programs to one text file.

    python script/third-party-licenses.py --target x86_64-pc-windows-msvc OUTPUT

Most of these licenses ask that their text goes with the binaries. The list comes from
cargo itself, for the released packages and one target, without build-time and test-only
libraries. A library that ships no license file is listed with the license it names; the
standard texts of those are at the end. Fails if a library names no license at all.
"""

import argparse
import json
import subprocess
import sys
from collections import deque
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
RELEASED = {"knurl", "agent-cli", "run-helper", "plugin-host"}
NAMES = ("license", "licence", "copying", "notice", "copyright", "unlicense")
MAX_BYTES = 512 * 1024


def packages(target):
    """The packages from outside this repository that end up in the programs."""
    output = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        cwd=REPO, check=True, stdout=subprocess.PIPE).stdout
    metadata = json.loads(output)
    by_id = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    ours = set(metadata["workspace_members"])
    queue = deque(i for i in ours if by_id[i]["name"] in RELEASED)
    if len(queue) != len(RELEASED):
        sys.exit("third-party-licenses: a released package is missing from the workspace")
    seen = set(queue)
    while queue:
        for dependency in nodes[queue.popleft()]["deps"]:
            linked = any(kind["kind"] is None for kind in dependency["dep_kinds"])
            if linked and dependency["pkg"] not in seen:
                seen.add(dependency["pkg"])
                queue.append(dependency["pkg"])
    found = [by_id[i] for i in seen - ours]
    return sorted(found, key=lambda p: (p["name"].lower(), p["version"]))


def license_files(package):
    """The texts of the package's license files, by name."""
    folder = Path(package["manifest_path"]).parent
    files = {p for p in folder.iterdir()
             if p.is_file() and p.name.lower().startswith(NAMES)}
    named = package.get("license_file")
    if named and (folder / named).is_file():
        files.add(folder / named)
    texts = []
    for path in sorted(files, key=lambda p: p.name.lower()):
        # "license.rs" and the like are code.
        if path.suffix.lower() in (".rs", ".py", ".toml") or path.stat().st_size > MAX_BYTES:
            continue
        text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
        texts.append((path.name, text.strip()))
    return texts


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--target", required=True)
    parser.add_argument("output", type=Path)
    options = parser.parse_args()

    libraries = packages(options.target)
    # The same text is printed once, with everything it covers.
    texts, without = {}, []
    for package in libraries:
        name = f"{package['name']} {package['version']}"
        files = license_files(package)
        if not files and not package.get("license"):
            sys.exit(f"third-party-licenses: {name} names no license")
        if not files:
            if not any(known in package["license"] for known in ("MIT", "Apache-2.0")):
                sys.exit(f"third-party-licenses: {name} ships no text for its license, "
                         f"{package['license']}; add it here")
            without.append(package)
        for _, text in files:
            texts.setdefault(text, []).append(name)

    rule = "=" * 80
    lines = [
        "Knurl contains the following open-source libraries. Thank you to their authors.",
        ""]
    for package in libraries:
        where = package.get("repository") or package.get("homepage") or ""
        license = package.get("license") or "see its text below"
        lines.append(f"{package['name']} {package['version']}: {license}  {where}".rstrip())
    for text, names in sorted(texts.items(), key=lambda item: item[1][0].lower()):
        lines += ["", rule, "\n".join(sorted(set(names))), rule, "", text]
    if without:
        lines += ["", rule, "Libraries that come without a license file", rule, ""]
        for package in without:
            authors = ", ".join(package.get("authors") or []) or "its authors"
            lines.append(f"{package['name']} {package['version']}: {package['license']}. "
                         f"Copyright {authors}.")
        for name in ("LICENSE-MIT", "LICENSE-APACHE"):
            text = (REPO / name).read_text(encoding="utf-8").replace("\r\n", "\n")
            # Only the terms: the copyright line in our copy is ours.
            text = "\n".join(l for l in text.split("\n") if not l.startswith("Copyright (c)"))
            lines += ["", rule, f"The terms of {name.removeprefix('LICENSE-')}", rule, "",
                      text.strip()]
    options.output.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    print(f"{len(libraries)} libraries, {len(without)} without a license file")


if __name__ == "__main__":
    main()
