"""Compares startup time, idle memory and idle CPU of Knurl and other editors.

    python bench/editors.py                     # Knurl, and VS Code if it is installed
    python bench/editors.py --runs 10 --idle 60 # numbers to publish
    python bench/editors.py --json bench/results/NAME.json

Every editor is measured from outside in the same way (docs/architecture/
PERFORMANCE_BENCHMARK_PLAN.md):

- Startup: from starting the program until the text of the opened file is on screen. The
  file is full of block characters, so "on screen" is when the middle of the window turns
  light on a dark theme. The picture is taken with PrintWindow, so windows may overlap.
- Idle memory: of the whole process tree after `--idle` seconds. Committed is all private
  memory it was given; in RAM is the private part there right now (what Task Manager
  shows). Memory shared with the graphics driver may be missing from the second one, so
  compare editors by the first.
- Idle CPU: processor time of that tree over `--idle` further seconds, in percent of one
  core. Both idle numbers are taken with a source file open. The cursor blinks as each
  editor does it: Knurl's stops 10 seconds after the last key press.

Each editor gets an empty profile of its own in a temporary folder, without extensions:
your settings are neither used nor changed. Runs alternate between the editors, so what
the computer does meanwhile hits all of them. The first run of each fills its caches and
is not counted; every other run is reported. These are warm starts.

Windows only so far.
"""

import argparse
import json
import os
import platform
import shutil
import stat
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
# An ordinary file for the idle measurements.
SOURCE = REPO / "crates/editor/src/buffer.rs"
SETTLE = 5  # seconds for the start itself, which `launch` does not wait for
GIVE_UP = 20  # seconds for one start


class Editor:
    def __init__(self, name, exe, version, arguments, settings):
        self.name, self.exe, self.version = name, exe, version
        self.arguments, self.settings = arguments, settings
        self.extensions = None  # a folder of installed ones, and where the profile has them
        self.alone = False  # whether it runs as one program, as Knurl does by itself

    def prepare(self, folder):
        """Makes its profile; returns the command to start it, without the file."""
        self.profile = folder / "".join(c for c in self.name if c.isalnum())
        path = self.profile / self.settings[0]
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps(self.settings[1]), encoding="utf-8")
        if self.extensions:
            source, place, names = self.extensions
            for name in names:
                copy = shutil.copytree if (source / name).is_dir() else shutil.copy2
                (self.profile / place).mkdir(exist_ok=True)
                copy(source / name, self.profile / place / name)
        self.command = [str(self.exe), *self.arguments(self.profile)]


def knurl(exe, name="knurl", extensions=None, full_access=()):
    """`extensions` is the `extensions` folder of a profile that has some installed. Their
    programs are turned on; those in `full_access` run without limits."""
    commit = subprocess.run(
        ["git", "describe", "--always", "--dirty"], cwd=REPO, capture_output=True, text=True)
    settings = {"workbench.setupCompleted": True, "workbench.colorTheme": "Graphite",
                "workbench.startupEditor": "none",
                # Else the question whether to trust the folder stays open over the window;
                # VS Code's is off too (--disable-workspace-trust).
                "languageServers.enabled": False}
    if extensions:
        # Extension programs run only with language servers on. The folder is trusted
        # beforehand (projects.py), and nothing but their hosts may start (`started`).
        settings |= {"extensions.runPrograms": True, "extensions.fullAccess": list(full_access),
                     "languageServers.enabled": True}
    editor = Editor(
        name, exe, commit.stdout.strip() or "unknown",
        lambda profile: ["--user-data-dir", str(profile)],
        ("settings.json", settings))
    editor.alone = not extensions
    if extensions:
        installed = [p.name for p in extensions.glob("vsix-*.json")]
        editor.extensions = (extensions, "extensions", ["programs", *installed])
        # Those with full access and the others run apart.
        full = {f"vsix-{name}.json" for name in full_access}
        editor.hosts = len({name in full for name in installed})
    return editor


def vscode(exe, name="VS Code", without=(), extensions=None):
    """`without` names built-in extensions to turn off; `extensions` is a folder of installed
    ones, all of which are used."""
    packages = list(exe.parent.glob("*/resources/app/package.json"))
    packages += [exe.parent / "resources/app/package.json"]
    versions = [json.loads(p.read_text(encoding="utf-8"))["version"]
                for p in packages if p.is_file()]
    settings = {
        "workbench.colorTheme": "Default Dark Modern",
        "workbench.startupEditor": "none",
        "telemetry.telemetryLevel": "off",
        "update.mode": "none",
        "chat.disableAIFeatures": True,
        "editor.minimap.enabled": False,
        "window.restoreWindows": "none",
    }
    editor = Editor(
        name, exe, versions[0] if versions else "unknown",
        lambda profile: [
            "--user-data-dir", str(profile), "--extensions-dir", str(profile / "ext"),
            "--skip-welcome", "--skip-release-notes",
            "--disable-workspace-trust", "--new-window",
            # The first option would undo the others; the extensions folder is empty anyway.
            *([f"--disable-extension={extension}" for extension in without]
              or ([] if extensions else ["--disable-extensions"]))],
        ("User/settings.json", settings))
    if extensions:
        editor.extensions = (extensions, "ext", [p.parent.name for p in
                                                 extensions.glob("*/package.json")])
    return editor


def vscode_programs(exe):
    """The ids of VS Code's built-in extensions that run code. The others are data, such as
    themes and highlighting rules."""
    found = []
    for path in [*exe.parent.glob("*/resources/app/extensions/*/package.json"),
                 *exe.parent.glob("resources/app/extensions/*/package.json")]:
        package = json.loads(path.read_text(encoding="utf-8"))
        if "main" in package or "browser" in package:
            found.append(f"{package['publisher']}.{package['name']}")
    return found


def find_vscode():
    for base in ("LOCALAPPDATA", "ProgramFiles"):
        if os.environ.get(base):
            sub = "Programs" if base == "LOCALAPPDATA" else ""
            exe = Path(os.environ[base]) / sub / "Microsoft VS Code" / "Code.exe"
            if exe.is_file():
                return exe
    return None


def environment():
    """Without what a surrounding VS Code terminal sets, which changes how Code.exe runs."""
    return {k: v for k, v in os.environ.items()
            if not k.startswith(("VSCODE_", "ELECTRON_"))}


def launch(editor, file):
    return subprocess.Popen(
        [*editor.command, str(file)], env=environment(), cwd=editor.profile,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def start(editor, file):
    """Starts it; returns the process and the seconds until the file was on screen."""
    began = time.perf_counter()
    process = launch(editor, file)
    try:
        while time.perf_counter() - began < GIVE_UP:
            for hwnd in win.windows(win.tree(process.pid)):
                if win.bright_share(hwnd) > 0.5:
                    return process, time.perf_counter() - began
            time.sleep(0.005)
        raise SystemExit(f"{editor.name}: the file was not on screen after {GIVE_UP} s")
    except BaseException:
        win.end(win.tree(process.pid))
        raise


def stop(process):
    """Closes it the way a user does, so that it saves its state; ends it if it stays."""
    pids = win.tree(process.pid)
    for hwnd in win.windows(pids):
        win.close(hwnd)
    try:
        process.wait(10)
    except subprocess.TimeoutExpired:
        pass
    time.sleep(0.3)
    win.end(win.tree(process.pid) if process.poll() is None else [])


def remove(folder):
    """Deletes the profiles; a program that just ended may hold its files a moment longer."""
    def writable(delete, path, _):
        try:  # Git makes its objects read-only, which Windows does not delete.
            os.chmod(path, stat.S_IWRITE)
            delete(path)
        except OSError:
            pass

    for _ in range(20):
        shutil.rmtree(folder, onerror=writable)
        if not folder.exists():
            return
        time.sleep(0.25)
    print(f"Could not delete {folder}", file=sys.stderr)


def measure(editors, runs, idle, folder):
    blocks = folder / "blocks.txt"
    blocks.write_text(("\u2588" * 120 + "\n") * 80, encoding="utf-8")
    source = folder / "source.rs"
    shutil.copyfile(SOURCE, source)
    results = {e.name: {"startup_seconds": []} for e in editors}
    for run in range(runs + 1):
        for editor in editors:
            process, seconds = start(editor, blocks)
            stop(process)
            if run > 0:
                results[editor.name]["startup_seconds"].append(round(seconds, 3))
    for editor in editors:
        process = launch(editor, source)
        try:
            rest = at_rest(process, idle)
            if editor.alone and rest["processes"] > 1:
                raise SystemExit(
                    f"{editor.name} started {rest['process_names']}: someone used its window "
                    "during the measurement, so the numbers mean nothing. Run it again.")
            results[editor.name].update(rest)
        finally:
            stop(process)
    return results


def at_rest(process, idle):
    """Memory and CPU use of an editor left alone with a source file open."""
    time.sleep(SETTLE + idle)
    pids = win.tree(process.pid)
    if not win.windows(pids):
        raise SystemExit("The editor has no window to measure.")
    resident, private, cpu = win.usage(pids)
    time.sleep(idle)
    _, _, after = win.usage(pids)
    return {
        "idle_memory_mb": round(resident / 2**20, 1),
        "idle_committed_mb": round(private / 2**20, 1),
        "idle_cpu_percent": round(100 * (after - cpu) / idle, 2),
        "processes": len(pids),
        "process_names": sorted(win.names(pids)),
    }


def machine():
    memory = None
    try:
        import winreg
        key = winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        cpu = winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
        import ctypes
        kilobytes = ctypes.c_ulonglong()
        ctypes.windll.kernel32.GetPhysicallyInstalledSystemMemory(ctypes.byref(kilobytes))
        memory = kilobytes.value // 2**20
    except OSError:
        cpu = platform.processor()
    return {"system": platform.platform(), "cpu": cpu, "threads": os.cpu_count(),
            "memory_gb": memory}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--runs", type=int, default=5, help="counted starts of each editor")
    parser.add_argument("--idle", type=int, default=10, help="seconds before and while idle")
    parser.add_argument("--knurl", type=Path,
                        default=REPO / "target/release/knurl.exe")
    parser.add_argument("--vscode", type=Path, default=find_vscode())
    parser.add_argument("--json", type=Path, help="write the results here")
    options = parser.parse_args()
    if options.runs < 1 or options.idle < 1:
        parser.error("--runs and --idle must be at least 1")
    if not options.knurl.is_file():
        parser.error(f"{options.knurl} is missing: cargo build --release -p knurl")

    # An older build would ignore the option and use, and change, the user's own profile.
    if b"--user-data-dir" not in options.knurl.read_bytes():
        parser.error(f"{options.knurl} is too old to run with a profile of its own")

    editors = [knurl(options.knurl)]
    if options.vscode:
        editors.append(vscode(options.vscode))
    folder = Path(tempfile.mkdtemp(prefix="knurl-bench-"))
    try:
        for editor in editors:
            editor.prepare(folder)
        results = measure(editors, options.runs, options.idle, folder)
    finally:
        remove(folder)

    print(f"{'':<12}{'start (median)':>16}{'slowest':>10}{'committed':>12}{'in RAM':>10}{'CPU idle':>10}")
    for editor in editors:
        r = results[editor.name]
        r["version"] = editor.version
        times = r["startup_seconds"]
        r["startup_median"] = round(statistics.median(times), 3)
        print(f"{editor.name:<12}{r['startup_median'] * 1000:>13.0f} ms"
              f"{max(times) * 1000:>7.0f} ms{r['idle_committed_mb']:>9.0f} MB{r['idle_memory_mb']:>7.0f} MB"
              f"{r['idle_cpu_percent']:>9.2f}%")
    if options.json:
        report = {
            "date": time.strftime("%Y-%m-%d"), "machine": machine(),
            "runs": options.runs, "idle_seconds": options.idle, "editors": results}
        options.json.parent.mkdir(parents=True, exist_ok=True)
        options.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if sys.platform != "win32":
        raise SystemExit("This benchmark runs on Windows only so far.")
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import windows as win
    main()
