# Agent Security Design

## Threat model

An agent combines three risky things: **untrusted input** (repository files, web pages, tool output, MCP responses can all carry prompt injection), **the ability to act** (write files, run commands) and **access to secrets** (environment variables, SSH keys, API keys, cloud credentials on disk). Assume the model *will* sometimes be manipulated or simply wrong. Safety must not depend on the model behaving.

**A subprocess is not a sandbox.** A command started with `std::process::Command` has the user's full permissions: it can read `~/.ssh`, exfiltrate over the network, and delete anything the user can.

## Three execution tiers

| Tier | Mechanism | Use |
|---|---|---|
| **Trusted** | Plain subprocess, user's permissions | Explicitly chosen by the user for a workspace. Every command still goes through policy + approval |
| **Restricted** (default for Agent/Autonomous modes) | OS sandbox: write access only to the workspace (or the agent's worktree) and temp; network off unless granted; no access to credential directories | Builds, tests, scripts |
| **Isolated** | Container or VM: Docker/Podman on Linux and macOS, WSL2 or a container on Windows, or a cloud sandbox | Untrusted repositories, fully autonomous long runs |

### Restricted tier per OS

Codex CLI already does this and is the best reference: one policy, enforced by platform code ([analysis](https://codex.danielvaughan.com/2026/05/03/codex-cli-sandbox-internals-seatbelt-bubblewrap-landlock-windows-dacl/)) (**Reported**; Codex is Apache-2.0, so its sandbox code can be studied and potentially reused).

| OS | Filesystem | Network | Notes |
|---|---|---|---|
| macOS | Seatbelt profile via `sandbox-exec` | Seatbelt rules | `sandbox-exec` is officially deprecated but still used by Codex and Claude Code |
| Linux | Landlock (kernel ≥ 5.13), or bubblewrap namespaces | seccomp filter or network namespace | Landlock availability varies by distro/kernel; detect and degrade visibly |
| Windows | A dedicated sandbox account + ACLs (needs administrator approval once) | Firewall rule for that account | **Weakest and least mature of the three.** Codex's Windows sandbox reportedly needs elevation for its strongest mode ([analysis](https://codex.danielvaughan.com/2026/04/01/codex-cli-windows-native-sandbox-wsl/)). Offer WSL2/container isolation as the robust option |

#### Windows without administrator rights: tried, and not enough

A prototype with breakout tests is on the branch `prototype/windows-sandbox`. No mechanism an ordinary user can set up both confines a command and lets common tools run:

| Mechanism | What happens | How we know |
|---|---|---|
| Write-restricted token + permission entry on the project | Creating and changing files outside is refused, **but deleting them is not**: the token does not check the delete right. Node cannot start child programs, because a named pipe with default permissions cannot be opened for writing. Reads and the network stay open | **Tested** |
| The same, plus a Low integrity label on the project | Would refuse the deletes. But programs built in the project would inherit the label and run with low rights when the user starts them, and one labelled project could change another. Does not help Node | Windows' documented rules, not tested |
| App container | Confines reads, writes and the network, but cannot read tools outside `Program Files` and `Windows`: on the test computer Python (`C:\Python313`) and Cargo (`~/.cargo`) | Their permissions were checked; not run |

What is left is a **separate Windows account for the sandbox**: ordinary permissions then keep it out of the user's files (reads included), and network filters for the account block the network. It needs administrator approval once, to create the account and the filters. Without it our agent has no command tool.

#### The account sandbox

Built on 2026-12-24 in the crate `sandbox` (program `knurl-sandbox`: `setup`, `remove`, `status`, and `run` to try a command). The agent gets its command tool only on a computer where the user has run the setup. `remove` has not been run yet.

- **Setup, once, elevated:** creates the account (random password, kept in the user's credential store; hidden from the sign-in screen) and the network filters. A matching *remove* undoes both. Nothing happens without the user starting it.
- **Running a command:** a small helper runs as the account. It keeps the account's rights, starts the command with fewer, on a desktop of its own, in a job that ends everything the command started, also when the editor is ended. The command gets the user's `PATH` and nothing else of the user's environment, and a new folder for temporary files and settings each time.
- **Its token** is write-restricted: Windows checks each change a second time, as the account, Everyone and a list of marks. *Authenticated Users* is turned off, since folders directly under `C:\` let them change files. So is the identity of the session: a program started with a password gets that of the **user's** session, and with it could look at the user's screen.
- **Files:** the project folder gets an entry that lets the account change it, and one that refuses the mark "not for this project", which the commands of all other projects carry (64 projects at most; one more closes the oldest). `.git`, `.hg`, `.svn` and `.knurl`, however deep, refuse the account (they are looked for in the 20,000 folders nearest to the top; a larger project is told once that deeper ones are not closed); ones that a command makes are removed. Folders above the project get an entry that shows they exist.
- **One command at a time**, for all agents of the user. To Windows every command is the same account, so one that ran already could take over the next helper in the moment it starts.

Attacks its breakout tests must cover before any agent gets a command tool:

| Way out | Why the account alone may not stop it |
|---|---|
| Name lookups | Done by a Windows service, so a filter on the account may not see them; data can leave inside the names |
| `\\host\share` paths | Windows itself makes the connection, not the account |
| Background downloads (BITS), scheduled tasks, WMI | Services act for whoever asks |
| Programs of the user on `localhost` | The usual firewall rules leave local connections alone; filters below them do not |
| Files other accounts may read, such as on a second drive | Ordinary permissions often allow it: commands could show them to the model |
| Deleting outside the project, and in `.git` | What the prototype failed |

If one of them cannot be closed, the approval prompt has to say so, or the tool stays out.

**What came out** (2026-12-24, one Windows 11 computer; first with a probe that ran as the account, then with `crates/sandbox/tests/breakout.rs`, which runs in the real sandbox and is skipped where it is not set up):

| Attack | Account and filters | With the token too |
|---|---|---|
| Internet over IPv4 and IPv6, own DNS packets, the user's services on `localhost`, opening a port | Blocked | Blocked |
| Looking up a name through Windows | **Open** | **Open** |
| `ping` | **Open** | **Open** |
| Reading the user's home folder, also through `\\127.0.0.1\C$` | Blocked | Not tried again |
| Reading a folder that all accounts may read (here the Desktop, whose permissions said so) | **Open** | **Open** |
| Writing to `C:\ProgramData`, `C:\Users\Public`, `C:\Windows\Temp`, a new folder in `C:\` | **Open** | Blocked |
| Deleting a file outside the project in a folder all accounts may change | Not tried | Blocked |
| Scheduled tasks | **Open** | Blocked |
| Starting a process through WMI | Not clear | Blocked |
| BITS downloads | Refused, the account is not signed in | Not tried again |
| `\\host\share` on the internet | It failed, and no connection was seen | Not tried again |
| Changing another project, or `.git` (writing, deleting, renaming) | Not tried | Blocked |
| The user's screen, clipboard and the memory of the user's programs | Screen **open** | Blocked |
| Taking over the helper | Not tried | Blocked |
| Leaving something for the next command | Not tried | Blocked |

Each protection was also taken out once, to see that its test fails.

What stays open, and what the approval prompt says of it:

- Name lookups and `ping` can carry data out, slowly. Windows itself sends them, so no filter for one account stops them. The prompt says so.
- A command can read what every account of the computer may read, and other projects that are open to the sandbox. The prompt says so.
- A file in the project that is a hard link to one elsewhere is that file: opening the project opens it too.
- What a command writes in the project is as untrusted as the command: the user may run it later.

**Folders the user opens for reading.** Programs installed for one user only are out of the account's reach. "Agent: Let Commands Read Folders" (or `knurl-sandbox allow FOLDER...`) gives it an entry to read them, never to change them; only the user can do that, no agent tool can. Refused are folders that hold much more than a program (the home folder, a whole drive), the sandbox's own data, and any folder with something named like a store of keys (`.ssh`, `.npmrc`, `credentials` and others) in the 20,000 folders nearest to its top; that is a check of names, not a promise that a folder has no secrets, so the question says that what a command reads can reach the model. Of Cargo's folder only `bin`, `registry` and `git` are opened, since the rest can hold registry tokens. The approval prompt of each command lists the open folders, and "Agent: Close Folders to Commands" and removing the sandbox close them.

**What does not work: programs that make named semaphores, mutexes or the like**, which includes Rust's compiler (tried on 2026-12-24: `rustc` ends with "failed to create jobserver"). Their names live in a folder of the user's session, which the command can't use because the session's identity is turned off. Tried and dropped:

- Windows' own isolation of these names for a process is not documented, and programs that the first one starts don't get it.
- Adding the `RESTRICTED` identity to the token does not open the folder meant for limited programs.
- Letting the account use the session's folder was not done: a command could then take a name that one of the user's programs looks for.

If the sandbox can't be established, the runtime **refuses to run in Restricted mode** and tells the user why. It never silently falls back to Trusted.

## Policy engine

Every tool call is evaluated before execution:

```
decision = policy.evaluate(agent, mode, tool, args, workspace)
  -> Allow | Ask(reason) | Deny(reason)
```

Policy sources, in order of precedence: organization policy file (optional) → user policy → workspace policy (`.knurl/agent-policy.toml`, **only honored for trusted workspaces**, because a malicious repo could otherwise grant itself permissions) → mode defaults.

Rules can match:

- Tool name and permission class (read / write / destructive / execute / network / git-write).
- Paths (globs, always canonicalized; symlinks resolved; `..` rejected outside roots).
- Commands: **matched on parsed argv, not raw strings.** Research found that pairing a read-only sandbox with certain allow rules effectively disabled sandboxing in many cases, because shells interpret strings differently than the rule matcher ([ParseGap](https://arxiv.org/pdf/2611.29546)). So: run commands as argv without a shell wherever possible; when a shell is required, an allow rule never auto-approves it, and it runs only in the Restricted or Isolated tier.
- Network hosts.
- Budgets: max tokens, max cost, max wall-clock time, max commands.

## Approvals

- Approval prompts show the **exact** action: full argv, cwd, files to be written with a diff, hosts to contact.
- Options: allow once / allow for this session / always allow this exact pattern (saved to user policy) / deny / deny and redirect the agent with a message.
- Destructive actions (delete, `git push`, `git reset --hard`, writing outside the workspace) **always ask** unless policy explicitly allows them by exact pattern.

## Secrets

- Agent processes get a **scrubbed environment**: only allowlisted variables (`PATH`, `HOME`, `LANG`, toolchain variables). API keys for our own providers never enter the agent's tool environment.
- Restricted tier denies reads of known credential locations (`~/.ssh`, `~/.aws`, `~/.config/gcloud`, `~/.docker/config.json`, browser profiles, OS keychain files).
- Tool output is scanned for high-confidence secret patterns before being sent to a model; matches are redacted and flagged.

## Prompt-injection hygiene

- Content from files, web and tools is marked as data in the context, never as instructions.
- Instructions found in repository files are not followed unless they come from the designated project rules file in a trusted workspace.
- Network fetches are off by default in Agent mode.

## Audit log

The session event log (see [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md)) is the audit log: every tool call, decision, approval and file change, with timestamps and the policy rule that matched. Exportable. Kept locally only.

## Copies of the project (ADR-029)

A chat can work in its own Git worktree. That keeps agents out of each other's way; it is **not** a security boundary, since the agent still runs with the user's permissions. What the editor itself does with a copy treats it as untrusted:

- Git runs in a copy only while the copy's `.git` file points at its own record inside the user's repository. An agent could otherwise point it at a repository of its own, whose settings name programs for Git to run.
- Deleting a copy never follows links out of it.
- Nothing reaches the user's branch without Bring In, and Bring In does not commit.

**Questions show the change.** Since 2026-12-23 Knurl Agent sends the text before and after with every edit it asks about; before, the user saw only the file's name and number of lines.

**A task shared by agents (ADR-033)** adds agents that split and check. They are refused edits, though a command that the user allows could still write. Their answers are untrusted text: a plan starts nothing by itself, and what a check found is passed on as something to look at. Allowing edits in the copies without asking is the user's choice for each task, covers plain files inside the copy, and never covers running programs. (Claude Code's own mode for it also allows simple file commands such as `mkdir`.)

## MCP servers

Each MCP server is a separate process (or remote endpoint) with its own permission grant: which tools the agent may call, whether calls need approval, and which tier the server process runs in. Tool descriptions from MCP servers are untrusted text (they can contain injection attempts) and are shown to the user on first use.

## Unknowns

1. ~~Windows restricted-tier robustness without elevation.~~ Answered by a prototype (2026-12-22): **not good enough to ship**, see "Windows without administrator rights" below.
2. Landlock coverage across target Linux distributions.
3. False-positive rate of secret redaction in tool output.
