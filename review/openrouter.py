"""Asks models on OpenRouter to review parts of Knurl, as docs/REVIEW_GUIDE.md asks.

Each area of the code (section 8 of the guide) goes to each model with the guide itself,
and each answer is saved in review/inbox/ for the maintainer, who checks every finding
before anything changes. The script only reads the repository and writes the inbox.

    python -I review/openrouter.py --list                 # the areas and their size
    python -I review/openrouter.py --area confinement --dry-run
    python -I review/openrouter.py --area confinement     # both free models
    python -I review/openrouter.py --all --model z-ai/glm-5.3:free

The key is read from OPENROUTER_API_KEY, or asked for without showing it. It is never
written anywhere. Free models may keep what is sent to them; send only code that may be
public.
"""

from __future__ import annotations

import argparse
import datetime
import fnmatch
import getpass
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INBOX = ROOT / "review" / "inbox"
API = "https://openrouter.ai/api/v1/chat/completions"
MODELS = ["z-ai/glm-5.3:free", "nvidia/nemotron-3-ultra-550b-a55b:free"]

# Characters of code in one request (about a quarter as many tokens). Free endpoints
# answer large requests less reliably, so an area above this is sent in parts.
MOST_CHARS = 400_000
# Tokens of the answer, thinking included (the free Nemotron endpoint allows 65,536), and
# at most this many of them for thinking, so that reasoning models leave room to write.
MOST_ANSWER_TOKENS = 64_000
MOST_THINKING_TOKENS = 24_000
MOST_ANSWER_BYTES = 1_000_000
MOST_TRIES = 4
LONGEST_WAIT = 120  # seconds, when the service says to wait
PAUSE = 4  # seconds between requests: free models allow about 20 a minute
TIMEOUT = 900  # seconds for one answer
CODE = ("*.rs", "*.cjs", "*.js", "*.mjs", "*.py", "*.ps1", "*.sh", "*.toml")

# Section 8 of the review guide, most important first. Paths are tracked files or
# folders; `!` takes paths out again.
AREAS: dict[str, list[str]] = {
    "confinement": [
        "crates/fileops/src",
        "crates/sandbox/src",
        "crates/git/src/copies.rs",
        "crates/workbench/src/workspace/agent_files.rs",
    ],
    "extension-boundary": [
        "crates/workbench/src/workspace/extension_host.rs",
        "crates/workbench/src/workspace/extension_debug.rs",
        "crates/workbench/src/workspace/extension_tasks.rs",
        "crates/workbench/src/workspace/extension_terminals.rs",
        "crates/workbench/src/workspace/custom_editors.rs",
        "crates/workbench/src/workspace/apply_edit.rs",
        "crates/workbench/src/language_servers/host.rs",
        "crates/workbench/src/language_servers/web_pages.rs",
    ],
    "extension-host": [
        "crates/extensions/host",
        "!crates/extensions/host/tests",
    ],
    "pages": ["crates/pages/src", "crates/workbench/src/web_page.rs"],
    "parsing": [
        "crates/session/src",
        "crates/extensions/src",
        "!crates/extensions/src/tests.rs",
        "!crates/extensions/src/programs/tests.rs",
        "crates/tasks/src",
        "crates/settings/src",
    ],
    "data-safety": [
        "crates/text/src/document.rs",
        "crates/workbench/src/workspace/session.rs",
        "crates/workbench/src/workspace/auto_save.rs",
        "crates/workbench/src/agent_panel/team",
    ],
    "agent-permissions": [
        "crates/agent/src",
        "crates/claude_code/src",
        "crates/acp/src",
        "crates/workbench/src/agent_panel/question.rs",
    ],
    "hot-paths": ["crates/editor/src", "crates/syntax/src", "crates/search/src"],
}

ASK = """You review Knurl, a native Rust code editor, as an outside reviewer. The project's \
own instructions for reviewers follow, then the code to review: {area}{part}.

Follow the guide exactly: check before you report, follow each path to its end (many \
checks happen one layer up; the guide's map says where), skip what section 7 already \
lists, and write every finding in the format of section 9. You only see part of the code, \
so mark a finding "unsure" when the check it misses could be in code you were not given. \
Ten verified findings beat fifty guesses; if you find nothing that holds up, say so.

Lines of code are numbered as `123| code`; cite them as `path:123`.

=== AGENTS.md ===
{agents}

=== docs/REVIEW_GUIDE.md ===
{guide}
"""


def tracked() -> list[str]:
    """The files git keeps, with forward slashes."""
    out = subprocess.run(
        ["git", "-C", str(ROOT), "ls-files", "-z"], capture_output=True, check=True
    ).stdout
    return [p for p in out.decode("utf-8").split("\0") if p]


def files_of(patterns: list[str], files: list[str]) -> list[str]:
    """The code files under `patterns`, without those under a `!` pattern, in order."""

    def under(path: str, pattern: str) -> bool:
        return path == pattern or path.startswith(pattern.rstrip("/") + "/")

    wanted = [p for p in patterns if not p.startswith("!")]
    left_out = [p[1:] for p in patterns if p.startswith("!")]
    return [
        f
        for f in files
        if any(under(f, w) for w in wanted)
        and not any(under(f, o) for o in left_out)
        and any(fnmatch.fnmatch(f.rsplit("/", 1)[-1], c) for c in CODE)
    ]


def numbered(path: str, text: str) -> str:
    lines = text.splitlines()
    body = "\n".join(f"{n}| {line}" for n, line in enumerate(lines, 1))
    return f"=== {path} ({len(lines)} lines) ===\n{body}\n"


def parts(files: list[str], read, most: int = MOST_CHARS) -> list[list[tuple[str, str]]]:
    """`files` with their numbered text, in groups of at most `most` characters. A file
    larger than that is a group of its own, cut at a line, with the rest left out and
    said so."""
    groups: list[list[tuple[str, str]]] = [[]]
    size = 0
    for path in files:
        text = numbered(path, read(path))
        if len(text) > most:
            cut = text.rfind("\n", 0, most)
            text = text[: cut if cut > 0 else most] + f"\n=== {path}: the rest is left out ===\n"
        if groups[-1] and size + len(text) > most:
            groups.append([])
            size = 0
        groups[-1].append((path, text))
        size += len(text)
    return [g for g in groups if g]


def read_file(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8", errors="replace")


def clean(text: str) -> str:
    """A model's answer as plain text: no control characters but new lines and tabs."""
    return re.sub(r"[\x00-\x08\x0b-\x1f\x7f\u202a-\u202e\u2066-\u2069]", "", text)


def short(model: str) -> str:
    name = model.split("/")[-1].split(":")[0]
    return re.sub(r"[^a-z0-9.-]+", "-", name.lower()).strip("-")[:40]


def request_body(model: str, system: str, code: str) -> dict:
    return {
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": code},
        ],
        "max_tokens": MOST_ANSWER_TOKENS,
        "reasoning": {"max_tokens": MOST_THINKING_TOKENS, "exclude": True},
        "temperature": 0.2,
    }


def ask(model: str, key: str, system: str, code: str) -> tuple[str, str]:
    """The model's answer and why it ended, after waiting when told to."""
    body = json.dumps(request_body(model, system, code)).encode("utf-8")
    headers = {
        "Authorization": f"Bearer {key}",
        "Content-Type": "application/json",
        "X-Title": "Knurl code review",
    }
    for attempt in range(1, MOST_TRIES + 1):
        request = urllib.request.Request(API, data=body, headers=headers, method="POST")
        print("    waiting for the answer (free models can take several minutes)…", flush=True)
        try:
            with urllib.request.urlopen(request, timeout=TIMEOUT) as response:
                raw = response.read(MOST_ANSWER_BYTES + 1)
            if len(raw) > MOST_ANSWER_BYTES:
                raise RuntimeError("the answer is larger than 1 MB")
            answer = json.loads(raw)
            if "error" in answer:
                raise RuntimeError(str(answer["error"])[:500])
            choice = answer["choices"][0]
            return clean(choice["message"].get("content") or ""), str(choice.get("finish_reason"))
        except urllib.error.HTTPError as error:
            said = error.read(4000).decode("utf-8", "replace")
            if error.code in (429, 502, 503) and attempt < MOST_TRIES:
                wait = min(int(error.headers.get("Retry-After") or 20 * attempt), LONGEST_WAIT)
                why = "rate-limited" if error.code == 429 else "provider unavailable"
                print(f"    {error.code} ({why}), trying again in {wait} s")
                time.sleep(wait)
                continue
            raise RuntimeError(f"HTTP {error.code}: {said[:500]}") from None
        except (urllib.error.URLError, TimeoutError) as error:
            if attempt < MOST_TRIES:
                time.sleep(10 * attempt)
                continue
            raise RuntimeError(f"no answer: {error}") from None
    raise RuntimeError("no answer")


def commit() -> str:
    out = subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"], capture_output=True, text=True
    )
    return out.stdout.strip() or "unknown"


def main() -> int:
    args = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    args.add_argument("--area", action="append", choices=list(AREAS), help="an area to review")
    args.add_argument("--all", action="store_true", help="every area, most important first")
    args.add_argument("--model", action="append", help=f"default: {', '.join(MODELS)}")
    args.add_argument("--list", action="store_true", help="show the areas and their size")
    args.add_argument("--dry-run", action="store_true", help="show what would be sent")
    args.add_argument("--again", action="store_true", help="ask again for answers already saved")
    args.add_argument("--most-requests", type=int, default=40, help="stop after this many")
    a = args.parse_args()

    files = tracked()
    if a.list or not (a.area or a.all):
        for name, patterns in AREAS.items():
            found = files_of(patterns, files)
            size = sum(len(numbered(f, read_file(f))) for f in found)
            print(f"{name:20} {len(found):4} files {size // 1000:6} k chars, "
                  f"{len(parts(found, read_file))} request(s) per model")
        return 0

    areas = list(AREAS) if a.all else a.area
    models = a.model or MODELS
    # Filled in by replacing, since the guide itself has braces in it.
    system = ASK.replace("{agents}", read_file("AGENTS.md")).replace(
        "{guide}", read_file("docs/REVIEW_GUIDE.md")
    )
    plan = []
    for area in areas:
        groups = parts(files_of(AREAS[area], files), read_file)
        for n, group in enumerate(groups, 1):
            part = f" (part {n} of {len(groups)})" if len(groups) > 1 else ""
            for model in models:
                suffix = f"-{n}" if len(groups) > 1 else ""
                out = INBOX / f"{datetime.date.today()}-{short(model)}-{area}{suffix}.md"
                plan.append((area, part, model, group, out))

    if a.dry_run:
        for area, part, model, group, out in plan:
            size = sum(len(t) for _, t in group)
            print(f"{out.name}: {model}, {len(group)} files, {size // 1000} k chars")
        return 0

    key = os.environ.get("OPENROUTER_API_KEY") or getpass.getpass("OpenRouter key (not shown): ")
    if not key.strip():
        print("No key given.")
        return 1
    INBOX.mkdir(parents=True, exist_ok=True)
    sent = 0
    for area, part, model, group, out in plan:
        if out.exists() and not a.again:
            print(f"{out.name}: already there (--again asks again)")
            continue
        if sent >= a.most_requests:
            print(f"Stopped after {sent} requests (--most-requests).")
            break
        if sent:
            time.sleep(PAUSE)
        sent += 1
        names = [p for p, _ in group]
        print(f"{out.name}: asking {model} about {len(names)} files…")
        started = time.monotonic()
        try:
            told = system.replace("{area}", area, 1).replace("{part}", part, 1)
            answer, ended = ask(model, key.strip(), told, "".join(t for _, t in group))
        except RuntimeError as error:
            print(f"    failed: {error}")
            continue
        if not answer.strip():
            # Nothing is saved, so that the next run asks again.
            print(f"    no answer text (it ended with {ended!r}); nothing saved")
            continue
        note = "" if ended == "stop" else f"\n> The answer ended early ({ended}); it may be cut off.\n"
        head = (
            f"# Review of {area}{part} by {model}\n\n"
            f"- Commit: {commit()}, asked {datetime.datetime.now():%Y-%m-%d %H:%M}, "
            f"answered in {time.monotonic() - started:.0f} s\n"
            f"- Made by review/openrouter.py; not checked yet. Every finding is a claim until "
            f"the maintainer has checked it.\n"
            f"- Files: {', '.join(names)}\n{note}\n---\n\n"
        )
        out.write_text(head + answer + "\n", encoding="utf-8", newline="\n")
        print(f"    saved ({len(answer) // 1000} k chars)")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        print("\nStopped. Answers saved so far stay in review/inbox/; run again to go on.")
        sys.exit(130)
