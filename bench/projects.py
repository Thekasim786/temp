"""Compares Knurl and VS Code on real projects and large files.

    python bench/projects.py --folder PROJECT --file BIG.js --file MINIFIED.js

What it adds to editors.py, whose profiles, settings and memory numbers it uses:

- A folder: from starting the program until the names in the file tree are on screen, then
  memory and CPU at rest with the project open.
- A file: from starting the program until its text is on screen, memory at rest, and the
  processor time that five seconds of scrolling cost.

VS Code has more in it than Knurl, and most of that comes as built-in extensions. So
each scenario is also measured in a VS Code with all of them off that run code, which leaves
the editor, its themes and its highlighting: the hardest comparison for Knurl, whose
Git support stays on.

VS Code starts its TypeScript service for JavaScript and TypeScript files; Knurl uses a
language server only if one is installed. So files are also measured in a VS Code without
that service, which compares the editors alone.

With --vscode-extensions and --knurl-extensions, folders are also measured in both editors
with the same extensions installed, and the report names those that had started when the
memory was taken. What they do is what they do for any user: they may use the network.

Each editor gets the same single argument. Files and folders are copied first, so nothing
is written to the originals. A file's copy begins with lines of block characters in a
comment, which is how its text is recognized on screen. Runs alternate between the editors
and the first of each is not counted.

The report names scenarios by size, never by path. Windows only so far.
"""

import argparse
import json
import re
import shutil
import statistics
import sys
import tempfile
import time
from pathlib import Path

# Its neighbours, also when Python runs with -I.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import editors
import windows as win

editors.win = win
MARKER_LINES = 25
SCROLL_SECONDS = 5
TREE = (0.05, 0.10, 0.17, 0.45)  # left, top, right, bottom of the tree in the window
TREE_TEXT = 150  # light pixels: several names, more than a heading


def tree_shows(hwnd):
    return win.light_pixels(hwnd, TREE) > TREE_TEXT


def text_shows(hwnd):
    return win.bright_share(hwnd) > 0.5


def start(editor, path, shows):
    """Starts it; returns the process and the seconds until `shows(window)`."""
    began = time.perf_counter()
    process = editors.launch(editor, path)
    try:
        while time.perf_counter() - began < editors.GIVE_UP:
            if any(shows(hwnd) for hwnd in win.windows(win.tree(process.pid))):
                return process, time.perf_counter() - began
            time.sleep(0.005)
        raise SystemExit(f"{editor.name}: nothing on screen after {editors.GIVE_UP} s")
    except BaseException:
        win.end(win.tree(process.pid))
        raise


def scroll(process):
    """Processor seconds for scrolling down with the wheel, and whether it moved."""
    pids = win.tree(process.pid)
    window = win.windows(pids)[0]
    before = win.usage(pids)[2]
    until = time.perf_counter() + SCROLL_SECONDS
    while time.perf_counter() < until:
        win.wheel(window, -1)
        time.sleep(1 / 60)
    time.sleep(0.5)
    return win.usage(win.tree(process.pid))[2] - before, not text_shows(window)


def measure(all_editors, scenario, runs, idle, pictures):
    path, shows = scenario["path"], scenario["shows"]
    results = {e.name: {"seconds": []} for e in all_editors}
    for run in range(runs + 1):
        for editor in all_editors:
            process, seconds = start(editor, path, shows)
            editors.stop(process)
            if run:
                results[editor.name]["seconds"].append(round(seconds, 3))
    for editor in all_editors:
        result = results[editor.name]
        process, _ = start(editor, path, shows)
        try:
            result.update(editors.at_rest(process, idle))
            if editor.extensions:
                result["extensions_running"] = started(editor, process)
            if pictures:
                name = f"{scenario['name']}-{editor.name}.bmp".replace(" ", "_").replace(",", "")
                win.picture(win.windows(win.tree(process.pid))[0], pictures / name)
            if shows is text_shows:
                cost, moved = scroll(process)
                if not moved:
                    print(f"{editor.name} did not scroll", file=sys.stderr)
                result["scroll_cpu_seconds"] = round(cost, 2) if moved else None
        finally:
            editors.stop(process)
        result["median"] = round(statistics.median(result["seconds"]), 3)
    return results


def started(editor, process):
    """The extensions that run in it, by its own account (VS Code), or how many programs run
    them (Knurl, which writes no log: one for those with limits, one for the others)."""
    logs = list(editor.profile.glob("logs/*/window*/exthost/exthost.log"))
    if logs:
        text = max(logs, key=lambda p: p.stat().st_mtime).read_text(encoding="utf-8")
        found = re.findall(r"_doActivateExtension ([\w.-]+)", text)
        return sorted({name for name in found if not name.startswith("vscode.")})
    names = win.names(win.tree(process.pid))
    # conhost.exe: Windows gives each host, a console program, one. It is counted.
    ours = ("knurl.exe", "node.exe", "conhost.exe")
    others = sorted({name for name in names if name.lower() not in ours})
    if others:
        raise SystemExit(f"{editor.name} started {others} as well: the numbers mean nothing")
    hosts = names.count("node.exe")
    if hosts != editor.hosts:
        raise SystemExit(f"{editor.name}: {hosts} of {editor.hosts} extension programs run")
    return hosts


def marked_copy(source, folder, number):
    text = source.read_bytes()
    marker = ("// " + "\u2588" * 120 + "\n").encode() * MARKER_LINES
    copy = folder / f"file{number}{source.suffix}"
    copy.write_bytes(marker + text)
    lines = text.count(b"\n") + 1
    return copy, f"{len(text) / 1e6:.1f} MB file, {lines} lines"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--folder", type=Path, action="append", default=[])
    parser.add_argument("--file", type=Path, action="append", default=[])
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--idle", type=int, default=10)
    parser.add_argument("--knurl", type=Path,
                        default=editors.REPO / "target/release/knurl.exe")
    parser.add_argument("--vscode", type=Path, default=editors.find_vscode())
    parser.add_argument("--vscode-extensions", type=Path,
                        help="a folder of installed ones, such as a copy of ~/.vscode/extensions")
    parser.add_argument("--knurl-extensions", type=Path,
                        help="the extensions folder of a profile with the same ones")
    parser.add_argument("--full-access", action="append", default=[],
                        help="an extension that runs without limits in knurl")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--pictures", type=Path, help="save what was measured, as BMP")
    options = parser.parse_args()
    if not options.vscode:
        parser.error("VS Code was not found: pass --vscode")
    if b"--user-data-dir" not in options.knurl.read_bytes():
        parser.error(f"{options.knurl} is too old to run with a profile of its own")

    both = [editors.knurl(options.knurl), editors.vscode(options.vscode)]
    plain = editors.vscode(options.vscode, "VS Code, no TS service",
                           ["vscode.typescript-language-features"])
    bare = editors.vscode(options.vscode, "VS Code, editor only",
                          editors.vscode_programs(options.vscode))
    extended = []
    if options.vscode_extensions and options.knurl_extensions:
        extended = [
            editors.knurl(options.knurl, "Knurl, extensions",
                              options.knurl_extensions, options.full_access),
            editors.vscode(options.vscode, "VS Code, extensions",
                           extensions=options.vscode_extensions)]
    elif options.vscode_extensions or options.knurl_extensions:
        parser.error("give the extensions of both editors, or of none")
    work = Path(tempfile.mkdtemp(prefix="knurl-bench-")).resolve()
    report = {}
    try:
        for editor in [*both, plain, bare, *extended]:
            editor.prepare(work)
        # VS Code is started with workspace trust off: the same for Knurl.
        for editor in [both[0], *extended[:1]]:
            (editor.profile / "trusted-folders.json").write_text(
                json.dumps({"folders": [str(work)]}), encoding="utf-8")
        scenarios = []
        for number, source in enumerate(options.folder):
            copy = work / f"project{number}"
            shutil.copytree(source, copy, symlinks=True)
            files = sum(1 for p in copy.rglob("*") if p.is_file())
            scenarios.append({"name": f"folder{number}", "path": copy, "shows": tree_shows,
                              "title": f"project of {files} files"})
        for number, source in enumerate(options.file):
            copy, title = marked_copy(source, work, number)
            scenarios.append({"name": f"file{number}", "path": copy, "shows": text_shows,
                              "title": title})
        if options.pictures:
            options.pictures.mkdir(parents=True, exist_ok=True)
        for scenario in scenarios:
            others = [plain] if scenario["shows"] is text_shows else extended
            compared = [*both, *others, bare]
            results = measure(compared, scenario, options.runs, options.idle, options.pictures)
            report[scenario["title"]] = results
            print(scenario["title"])
            for name, r in results.items():
                line = (f"  {name:<23}{r['median'] * 1000:>6.0f} ms (slowest "
                        f"{max(r['seconds']) * 1000:.0f}){r['idle_committed_mb']:>7.0f} MB committed"
                        f"{r['idle_memory_mb']:>6.0f} MB in RAM{r['idle_cpu_percent']:>6.2f}% CPU idle"
                        f"{r['processes']:>4} processes")
                if "scroll_cpu_seconds" in r:
                    line += f", scrolling {r['scroll_cpu_seconds']} CPU s"
                if "extensions_running" in r:
                    line += f", extensions running: {r['extensions_running']}"
                print(line, flush=True)
    finally:
        editors.remove(work)
    if options.json:
        options.json.write_text(json.dumps({
            "date": time.strftime("%Y-%m-%d"), "machine": editors.machine(),
            "versions": {e.name: e.version for e in both}, "runs": options.runs,
            "idle_seconds": options.idle, "scenarios": report}, indent=2) + "\n",
            encoding="utf-8")


if __name__ == "__main__":
    if sys.platform != "win32":
        raise SystemExit("This benchmark runs on Windows only so far.")
    main()
