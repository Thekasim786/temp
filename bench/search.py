"""Compares Knurl's folder search with ripgrep, the program VS Code searches with.

    python bench/search.py --folder PROJECT --text WORD [--rg RG.EXE]

Both search the same files (hidden ones too, .gitignore respected, .git left out) for the
same text, ignoring case, and both deliver every match with its line. ripgrep is a program
of its own, so its times include starting it, as they do in VS Code. Runs alternate and the
first is not counted.
"""

import argparse
import json
import statistics
import subprocess
import sys
import time
from pathlib import Path

# Its neighbours, also when Python runs with -I.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import editors

EXE = editors.REPO / "target/release/examples/time_search.exe"


def ours(folder, text):
    out = subprocess.run([EXE, folder, text], capture_output=True, text=True, check=True)
    ms, matches, files = out.stdout.split()
    return float(ms), int(matches), int(files)


def ripgrep(rg, folder, text):
    began = time.perf_counter()
    out = subprocess.run(
        [rg, "--no-config", "--json", "--hidden", "--no-require-git", "--glob", "!.git",
         "--ignore-case", "--fixed-strings", "--", text, folder], capture_output=True)
    ms = (time.perf_counter() - began) * 1000
    stats = json.loads(out.stdout.splitlines()[-1])["data"]["stats"]
    return ms, stats["matches"], stats["searches"]


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--folder", type=Path, required=True)
    parser.add_argument("--text", required=True)
    parser.add_argument("--rg", type=Path)
    parser.add_argument("--runs", type=int, default=10)
    options = parser.parse_args()
    if not options.rg:
        vscode = editors.find_vscode()
        found = vscode and next(vscode.parent.glob("*/resources/app/**/@vscode/**/rg.exe"), None)
        if not found:
            parser.error("ripgrep was not found: pass --rg")
        options.rg = found
    if not EXE.is_file():
        parser.error("run: cargo build --release -p search --example time_search")
    results = {"knurl": [], "ripgrep": []}
    for run in range(options.runs + 1):
        for name, measured in (("knurl", ours(options.folder, options.text)),
                               ("ripgrep", ripgrep(options.rg, options.folder, options.text))):
            if run:
                results[name].append(measured)
    for name, measured in results.items():
        times = [m[0] for m in measured]
        print(f"{name:<10}{statistics.median(times):>7.0f} ms (slowest {max(times):.0f})"
              f"{measured[-1][1]:>9} matches{measured[-1][2]:>8} files")


if __name__ == "__main__":
    main()
