# Remote development over SSH: design

Status: design, not built yet (2026-12-25). Not part of version 1: it comes after the first
release, once there is a machine to test it against. Reviewers: this is the plan to check before code
exists. Findings on it go to `review/inbox/` like any other.

## What it is for

Open a folder on another machine (a server, a VM, a cloud box) and work in it as if it were
local: the file tree, editing and saving, search, terminals, tasks, Git, language servers,
debuggers and agents all act on the remote machine. The window, the drawing and the
keyboard stay local, so typing never waits for the network.

## The shape

```
 Knurl (this computer)                         the remote machine
 ┌───────────────────────┐   ssh (the system's  ┌──────────────────────────────┐
 │ window, editor, views │   own client), one   │ knurl-remote (started by ssh) │
 │ RemoteHost ───────────┼── stdio stream ──────┼─ files, watching, search      │
 │                       │   (framed, multi-    │ processes: terminals (pty),   │
 │                       │   plexed channels)   │ tasks, git, language servers, │
 └───────────────────────┘                      │ debuggers, agents             │
                                                └──────────────────────────────┘
```

- **Knurl starts the system's `ssh`** as `ssh [options] -- <host> <command>`: the user's
  `~/.ssh/config`, keys, agent, jump hosts and `known_hosts` all work, and Knurl holds no
  SSH code and no secrets of its own. One ssh process per remote window; nothing listens
  on a port on either side.
- **`knurl-remote`** is a small program of ours, built from the same GUI-free crates the
  editor uses (`fileops`, `search`, `text`, `procs`, `git`'s argument building), so the
  remote behaves as local does. It talks only on its stdin/stdout.
- **One layer, not 700 edits.** Crates that touch files or start programs go through a
  `Host`: read, write (atomic), list, stat, watch, rename, delete, search, spawn (argument
  array, folder, environment; pipes or a pty). The local `Host` is what the code does today;
  `RemoteHost` sends the same requests to `knurl-remote`. A language server, a debug adapter
  or `git` is then a byte stream either way, so the LSP, DAP and Git code does not change.
  Moving each crate onto `Host` is the bulk of the work and goes crate by crate, each with
  its tests run against both hosts.

## The wire

- Frames: length-prefixed (a byte limit for each), a channel number, a kind. JSON for
  requests and answers; raw bytes for file contents, pty and process streams.
- **Channels with flow control:** each stream (a terminal, a language server, a file being
  read) has its own window of bytes in flight, so a large file or a chatty server never
  holds up a keystroke or a save. Every queue is bounded; a stream that exceeds its limits
  is ended with a message, not buffered forever.
- Requests have numbers and time-outs; a dropped connection fails every waiting request at
  once, and the window says so (see "Lost connection").

## Installing the remote program

- Built for Linux x86-64 and arm64 (static, musl) by our release script; its SHA-256 is
  compiled into the editor.
- On connect, Knurl asks the remote its system and machine (`uname -sm`, as an argument
  array through ssh), and looks for `~/.knurl-server/<version>-<hash>/knurl-remote`. If it
  is missing it is sent over the same ssh connection into a new private folder (0700),
  checked by its hash on arrival, and only then moved into place, so a half-sent copy never
  runs. Old versions are removed when no window uses them.
- No download from the internet on the remote, and nothing installed system-wide; the
  remote needs no root.

## Security

The remote machine is treated as **untrusted by this computer**, like a downloaded project:

- Nothing from the remote can read or write local files, start local programs or open
  links without the existing question. The protocol has no requests from the remote to the
  editor except answers and events for things the editor asked for.
- Every path, name and byte count from the remote is checked and bounded as files and
  process output are today. Folder trust applies to a remote folder as to a local one (it is
  asked for by host and path).
- The host name is checked before it reaches `ssh` (no leading `-`, no spaces or control
  characters) and comes after `--`, so a crafted name can't become an ssh option.
- **Passwords and host keys:** ssh asks for them through `SSH_ASKPASS` pointed at Knurl
  itself (`SSH_ASKPASS_REQUIRE=force`), so the question appears in the editor, with the
  fingerprint for a new host key. Nothing typed is stored. Keys and agents are ssh's own.
- `knurl-remote` opens no port. Port forwarding, when built, is the user's explicit choice,
  per port, through ssh (`-L`), bound to 127.0.0.1 here.
- Agents on a remote folder run there, with the same approval rules. The command sandbox is
  Windows-only, so on a Linux remote an agent's commands run as the user, and the approval
  question says so.

## Lost connection

Typing goes on locally. Unsaved text is kept (as for local files, ADR-034), saving waits
and says so, and Knurl reconnects by itself a few times with growing pauses; terminals and
servers on the remote end with the connection and are started again after it. A save that
was under way is retried only if the file did not change on the remote meanwhile.

## Order of building

1. **Connect and files:** "Connect to Host..." (hosts from `~/.ssh/config`, or typed), the
   wire, installing `knurl-remote`, the file tree, opening and saving (atomic on the remote,
   external changes detected), watching, search and replace. The window title and status
   bar show the host.
2. **Terminals and tasks:** a pty on the remote; tasks and Run Code.
3. **Git**, then **language servers** and **debuggers** (byte streams over the wire).
4. **Agents** (Claude Code and others run on the remote) and **port forwarding**.
5. Extension programs on the remote (their Node host runs there), last.

Each step is usable by itself and comes with its tests: the whole protocol is tested against
`knurl-remote` running on this computer through a stand-in for ssh, and each step is tried
against a real SSH server before it is called done.

## Open

- A real SSH server to try it on (a Linux VM, WSL, or Windows' own OpenSSH Server).
- Windows remotes: `knurl-remote` builds for Windows too, but ptys and paths differ; after
  Linux.
- macOS remotes: after Linux, once there is a Mac to try it on.
