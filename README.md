<img src="assets/icon/knurl.svg" alt="" width="96" height="96">

# Knurl

A fast, resource-efficient native code editor written in Rust.

Knurl is built on [GPUI](https://crates.io/crates/gpui), a GPU-accelerated UI framework. Text is stored in a [rope](https://crates.io/crates/ropey), syntax is parsed incrementally with [tree-sitter](https://tree-sitter.github.io/), and only the lines on screen are laid out and drawn.

> **Status: early prototype.** It edits files in a folder with tabs, find and replace, syntax highlighting, language servers, an integrated terminal and Git source control, but it is not ready to replace your main editor yet.

The goal is a complete native IDE first, then a built-in AI agent platform. See [docs/architecture/ARCHITECTURE.md](docs/architecture/ARCHITECTURE.md) for the plan and [docs/architecture/ROADMAP.md](docs/architecture/ROADMAP.md) for the phases.

## Features today

- VS Code-style title bar with menus, Back/Forward and a command center
- Welcome page with start actions, recent folders and a short setup (theme, shortcuts)
- A right-click menu in the code: definitions, references, rename, format, quick fix and the clipboard, with only what the language server of the file can do
- Command palette (Ctrl+Shift+P), Go to File (Ctrl+P), Go to Line (Ctrl+G), Open Recent (Ctrl+R)
- Explorer: a file tree that loads folders in the background and updates itself when files change on disk; new file and folder, rename (F2) and delete to the Recycle Bin / Trash (Delete), with names checked as you type and nothing ever overwritten; open files follow a rename and reload when another program changes them; cut, copy and paste (Ctrl+X/C/V) and drag and drop move or copy files between folders (hold Ctrl to copy), never replacing an existing file, and files dropped from other programs are copied in
- Integrated terminal (Ctrl+`, new terminal Ctrl+Shift+`, toggle the panel Ctrl+J): several terminals in a resizable bottom panel, using your default shell (PowerShell, Command Prompt or Git Bash on Windows; `$SHELL` elsewhere) or a profile from `terminal.integrated.profiles.*` in settings.json; colors follow the theme; drag to select, then Ctrl+C or right-click copies (with nothing selected, Ctrl+C goes to the program and right-click pastes); multi-line pastes ask first
- Processes (Help > Open Process Explorer, or the PROCESSES tab in the bottom panel): Knurl, each language server and each terminal shell with its process id, how many processes it runs, and its processor share and memory, counting everything it started (a language server's helpers, the programs run in a terminal); restart or stop a language server, kill a terminal, or cancel the running git command. Measured every 2 seconds, only while the view is open
- Split editors (Ctrl+\, or View > Split Editor Right/Down): up to 8 groups, drag the divider to resize, Ctrl+1..8 to focus a group, Ctrl+Alt+Left/Right to move an editor between groups, or drag tabs between groups and to a group's edge to split it (files dragged from the Explorer open where they are dropped); a file open in two groups is one document, so edits, undo and unsaved state are shared
- Four built-in color themes, more from VS Code extensions, and interface zoom
- Side bar and agent panel as wide as you like: drag the edge, double-click it for the normal width. Each folder remembers its own
- Snippets with places to fill in (Tab, Shift+Tab): your own, those of VS Code extensions, and those of language servers
- File type icons in the Explorer, tabs, search and Go to File, drawn for this project; changed files and their folders in Git's colors in the Explorer, which follows the file you are editing (`explorer.autoReveal`)
- Outline: the classes, functions and headings of the file you are in, under the Explorer's files (closed until you click it); it follows the cursor, and a click goes to a line. It reads the file itself, so it needs no language server
- Breadcrumbs above the editor (`breadcrumbs.enabled`): click a folder to show it in the Explorer, or the file name to go to a symbol
- Multiple tabs, with unsaved-change markers; tabs for files with the same name show the folder that tells them apart
- Language servers (see below): problems underlined as you type with a count in the status bar (F8 / Shift+F8 step through them), hover information, completion as you type (Ctrl+Space to ask), and Go to Definition (F12 or Ctrl+Click; Alt+Left goes back)
- The Problems panel (Ctrl+Shift+M, or click the problem count): every error, warning and note in the folder, grouped by file; click one, or use the arrow keys and Enter, to go to it
- Go to Symbol in Editor (Ctrl+Shift+O, or `@` in the quick open box; it also works without a language server) and in Workspace (Ctrl+T, or `#`), Go to Implementations (Ctrl+F12) and Go to Type Definition (several results open a peek), highlights on the other uses of the symbol under the cursor, and inlay hints (types and parameter names shown inside the code)
- Peek views: Peek References (Shift+F12), Peek Definition (Alt+F12) and Peek Implementation (Ctrl+Shift+F12) open under the cursor's line, with the places grouped by file beside an editor showing the selected one (files open in a tab are edited right there; others show read-only); Up/Down step through them, Enter or a double-click opens one, Escape closes
- Find All References as a list (Shift+Alt+F12), Rename Symbol across files (F2), Quick Fix and other code actions (Ctrl+.), Format Document (Shift+Alt+F) and Format Selection (Ctrl+K Ctrl+F), and parameter hints while you type a call (Ctrl+Shift+Space to ask)
- Source Control (Ctrl+Shift+G, see below): changed files grouped as merge conflicts, staged and changes, stage, unstage and discard (discarded new files go to the Recycle Bin / Trash), commit (Ctrl+Enter in the message box), switch and create branches, pull, push and fetch; colored bars in the gutter show added, changed and deleted lines as you type, and clicking one shows the old lines with Stage and Revert; a diff editor, side by side or inline (click a changed file); stash, merge, rebase, delete branch, undo last commit; blame for the cursor's line; file history that follows renames; a commit graph of every branch; the branch and sync state sit in the status bar
- Markdown preview (Ctrl+Shift+V, or Ctrl+K V beside the text): updates as you type and scrolls along with the text; links to headings and to files in the folder work, and a double-click goes to the text. Nothing in a document runs or loads: HTML is shown as text and pictures as links
- Run Code (Ctrl+Alt+N, or the ▷ button above the editor, see below): runs the file, or the selected code, or its project (Flutter, Android, Gradle, Maven, .NET, npm and more), in a terminal, for over 30 languages; Ctrl+Alt+M stops it
- Prettier (see below): Format Document and format on save for JavaScript, TypeScript, CSS, HTML, JSON, Markdown, YAML and more, with the project's own Prettier
- Run and Debug (F5, see below): breakpoints (F9 or a click beside the line number), conditional and hit-count breakpoints and logpoints, stepping (F10, F11, Shift+F11), variables, watch expressions, the call stack and a Debug Console that evaluates expressions where the program stopped; configurations come from `.vscode/launch.json`
- Syntax highlighting for 88 languages. The common ones have a full grammar; 36 others (OCaml, Julia, Perl, Objective-C, F#, Fortran, shaders and so on) are colored by their words, strings and comments, without bracket matching or Expand Selection by syntax. A grammar loads in the background the first time its language is used
- Settings (Ctrl+,): the settings people change most, searchable, each with what it does, its value and a Reset; the button Open settings.json has the rest. Your comments in the file stay
- The font of code and of the terminal: `editor.fontFamily` (the first installed one of a list), `editor.fontSize`, `editor.lineHeight` and `terminal.integrated.fontSize`
- `files.associations` in settings.json gives any file name a language, as in VS Code: `{"*.foo": "python"}`
- Find and replace in the current file, in a bar that floats over the editor, with match highlighting, match case, whole word, regular expressions with `$1` groups (Alt+R) and find in selection (Alt+L)
- Code inside other files in its own colors: scripts and styles in HTML, Vue and Svelte, and code blocks in Markdown. Comment toggling uses that language's comments there
- Change Language Mode (Ctrl+K M, or click the language in the status bar) to pick the highlighting for a file
- Search the whole folder (Ctrl+Shift+F) and replace in files (Ctrl+Shift+H): match case, whole word, regular expressions with `$1` groups, files to include and exclude, .gitignore respected, results streamed as they are found, a preview of each replacement, and unsaved editor text searched instead of the copy on disk
- Multiple cursors: Ctrl+D adds the next occurrence, Ctrl+Shift+L selects all occurrences, Ctrl+Alt+Up/Down and Alt+Click add cursors, Shift+Alt+I puts one at each selected line's end, and Escape goes back to one; typing, deleting, copy and paste and the line commands work at every cursor
- Line editing: move, copy, delete and join lines, toggle comments, change case, sort lines, go to bracket, expand and shrink selection
- Word wrap (Alt+Z, or View > Word Wrap; `editor.wordWrap` "on", "wordWrapColumn" or "bounded" with `editor.wordWrapColumn` in settings.json), with wrapped rows indented like their line
- Indentation per file: found from the file itself, or from `editor.tabSize`, `editor.insertSpaces`, `editor.indentSize` and `editor.detectIndentation` (also per language, in a `"[python]": { ... }` block). Go and Makefiles get tabs. The status bar shows it; click it to choose another
- `.editorconfig` files are followed without an extension: indentation, `trim_trailing_whitespace`, `insert_final_newline` and `end_of_line` (`lf`, `crlf`); not `charset`. The settings `files.trimTrailingWhitespace` and `files.insertFinalNewline` do the same where a project says nothing
- Problems written after their lines, as Error Lens does it: View > Toggle Problems After Lines, or `"errorLens.enabled": true`. Off by default
- Both tags of a pair renamed together in HTML, XML, JSX, Vue and the like: "Toggle Renaming Both Tags of a Pair" in the command palette, or `"editor.linkedEditing": true` (also per language). Off by default
- Code folding by indentation: click the chevrons in the gutter, or Fold / Unfold (Ctrl+Shift+[ and ]), Toggle Fold (Ctrl+K Ctrl+L), Fold All (Ctrl+K Ctrl+0), Unfold All (Ctrl+K Ctrl+J) and the recursive versions; folds follow edits and open when an edit or a jump reaches inside them
- The cursor moves over accented letters, flags and emoji as one character, and very long lines (minified files) stay fast: only the part on screen is drawn
- Several windows (Ctrl+Shift+N): each is a process of its own, so a crash in one leaves the unsaved work in the others alone. They share settings, shortcuts, trusted folders, recent files and breakpoints, and one window's changes to those never overwrite another's
- Output (Ctrl+Shift+U): the Git commands Knurl ran, with how long they took and why they failed, and what language servers say. Passwords in repository addresses are left out
- Large files: files over 4 MB are read in the background while the window stays usable, syntax colors arrive after the text, and files up to 512 MB open (bigger ones are refused with a clear message)
- Brackets and quotes close themselves, as in VS Code: typing `(` writes `()`, typing `)` before one the editor wrote steps over it, Backspace between an empty pair deletes both, and a bracket or quote typed over a selection wraps it. Each language has its own list (no `'` pairing in Rust, backticks in JavaScript and Go), and `editor.autoClosingBrackets`, `editor.autoClosingQuotes`, `editor.autoSurround`, `editor.autoClosingOvertype` and `editor.autoClosingDelete` change it (also per language)
- Undo and redo, auto-indent, indent and outdent of selected lines
- Copy, cut and paste (with nothing selected, they act on the whole line)
- Input method (IME) support for languages such as Chinese, Japanese and Korean
- Keeps a file's CRLF or LF line endings
- Change a file's encoding (reopen or save with one of 26) and its line endings by clicking them in the status bar
- Closing never loses work: a folder's tabs, splits and cursors come back when you open it again, and so does text you had not saved, also after a crash or a power cut (up to the last few seconds of typing). Turn it off with `"files.hotExit": "off"` (closing then asks) or `"window.restoreWindows": "none"`
- Auto Save, off by default (File > Toggle Auto Save, or `files.autoSave`: "afterDelay", "onFocusChange", "onWindowChange"). It never overwrites a file that another program changed
- Sticky scroll: the class, function and loop you are in stay at the top while you scroll; click one to go to it (`editor.stickyScroll.enabled`)
- Indentation guides, with the cursor's block brighter (`editor.guides.indentation`), marks for spaces and tabs (View > Toggle Render Whitespace), and rulers (`"editor.rulers": [80, 100]`)
- Pictures (PNG, JPEG, WebP, GIF, BMP) open in a tab: Ctrl+wheel or + and - to zoom, 0 to fit, 1 for full size, drag to move. Animated GIF, WebP and PNG files play, Space stops them; SVG files open as text

### Coming soon (not in version 1)

- Remote development over SSH: open a folder on another machine and work in it as if it were local. It is designed ([REMOTE_DESIGN.md](docs/architecture/REMOTE_DESIGN.md)) but not built, and nothing in the app offers it yet.

## Speed and memory

Measured on 2026-12-25 on one laptop left idle (Ryzen 5 5600H, 16 GB, Windows 11), with a release build made as the installer makes it, and the same source file open in both editors:

| | Start until the file is visible | Memory, committed | Memory, in RAM | Processor while idle |
|---|---|---|---|---|
| Knurl (build c100830) | 0.41 s | 121 MB | 22 MB | 0.10% of one core |
| VS Code 1.151.1 | 1.64 s | 1005 MB | 562 MB | 1.09% of one core |

Startup is the median of 10 warm starts; memory and processor time are for all of an editor's processes, over one minute at rest. Each editor had a fresh profile without extensions or language servers, which add to both. "In RAM" may leave out memory shared with the graphics driver, so compare the committed column. One minute of processor use at rest says little on its own: on 2026-12-24, with the laptop busy with other work, both editors used 0.6%; with it idle, Knurl used 0.1 to 0.3% in every window measured, and VS Code 0.4 to 1.1%. VS Code also does more than Knurl does. On real work (build aed76c0, median of 5 warm starts, memory 20 seconds after the start):

| | | Start until it is visible | Memory, committed | Processor time for 5 s of scrolling |
|---|---|---|---|---|
| Project of 34,000 files | Knurl | 0.43 s | 119 MB | |
| | VS Code | 1.72 s | 1335 MB | |
| JavaScript file, 1.5 MB, 41,000 lines | Knurl | 0.42 s | 164 MB | 1.2 s |
| | VS Code | 1.88 s | 2136 MB | 5.8 s |
| | VS Code without its TypeScript service | 1.80 s | 1688 MB | 4.8 s |
| Minified JavaScript, 2.4 MB, one line of 2.39 MB | Knurl | 0.41 s | 256 MB | 1.0 s |
| | VS Code | 1.90 s | 2336 MB | 1.3 s |
| | VS Code without its TypeScript service | 1.76 s | 1339 MB | 0.8 s |

No extensions were installed in VS Code, but it brings 35 of its own that run code (Git, JavaScript, Markdown, debugging and so on), and it does more than Knurl. So this is the hardest comparison for us: VS Code with all 35 turned off, only the editor, themes and highlighting left (build 8493f98, whose Git support stayed on):

| | | Start until it is visible | Memory, committed | Processor time for 5 s of scrolling |
|---|---|---|---|---|
| Project of 3,900 files | Knurl | 0.42 s | 119 MB | |
| | VS Code, editor only | 1.64 s | 1220 MB | |
| JavaScript file, 1.5 MB, 41,000 lines | Knurl | 0.42 s | 164 MB | 1.3 s |
| | VS Code, editor only | 1.77 s | 1372 MB | 4.6 s |

VS Code understands JavaScript out of the box, which is part of its memory; Knurl needs a language server installed for that, and the server would add its own. Searching a project for text took Knurl 13 to 115 ms and ripgrep, which VS Code searches with, 34 to 281 ms, with the same matches; ripgrep's times include starting it.

**With the same extensions in both** (Live Server, Google Antigravity and Kimi Code, the same versions; build c100830, Knurl's own source as the project, 509 files, median of 10 warm starts, memory 35 seconds after the start, processor over the next 30 seconds):

| | Start until it is visible | Memory, committed | Memory, in RAM | Processor while idle |
|---|---|---|---|---|
| Knurl, no extensions | 0.41 s | 119 MB | 21 MB | 0.21% |
| Knurl, 3 extensions | 0.40 s | 211 MB | 98 MB | 0.26% |
| VS Code, no extensions | 1.63 s | 948 MB | 550 MB | 0.36% |
| VS Code, 3 extensions | 1.64 s | 1179 MB | 709 MB | 6.15% |
| VS Code, its own 35 extensions off | 1.56 s | 921 MB | 508 MB | 0.68% |

Live Server and Antigravity were running in both when the memory was taken; Kimi Code starts in neither until it is used, and no chat page was open. Processor use is from one 30-second window each: the 6.15% of VS Code with extensions is what its extensions did then (most likely Antigravity at work in the background), not a steady figure. On 2026-12-24 (build e4e068f, laptop busy), Knurl with these extensions used 0.3 to 3.7%; the cause was fixed in build 52c8c8d, and this run is the first to show it.

One machine is not every machine: run it on yours (Windows, Python 3, a release build):

```sh
cargo build --release
python bench/editors.py --runs 10 --idle 60
python bench/projects.py --folder PROJECT --file BIG.js   # --help: with extensions
cargo build --release -p search --example time_search
python bench/search.py --folder PROJECT --text WORD
```

It uses throwaway profiles and leaves your settings alone. The raw numbers are in [bench/results](bench/results), the method and the targets we miss in the [benchmark plan](docs/architecture/PERFORMANCE_BENCHMARK_PLAN.md).

## Install (Windows)

Run `knurl-<version>-windows-x64-setup.exe`. It installs for your user account only (no administrator rights needed) into `%LOCALAPPDATA%\Programs\knurl`, with a Start menu entry. Optional: a desktop shortcut, "Open with knurl" in File Explorer (on Windows 11, under "Show more options"), and adding Knurl to PATH so `knurl .` works in a terminal. Uninstall from Settings → Apps; your settings in `%APPDATA%\knurl` are kept.

The zip has the same programs, without installing anything.

The test builds published so far are not code-signed, so the first time, Windows SmartScreen says it "protected your PC": choose **More info**, then **Run anyway**. Check the download against `SHA256SUMS.txt` first (`Get-FileHash <file>` in PowerShell).

Signing a release: `script/package-windows.ps1 -CertificateThumbprint <thumbprint>` signs both programs, the installer and its uninstaller with a certificate from the Windows certificate store (a USB token, Certum's SimplySign, or another code-signing certificate), timestamped, and checks every signature before finishing. `-AzureSigningDlib` and `-AzureSigningMetadata` sign with Azure Artifact Signing instead. `Get-Help script\package-windows.ps1 -Full` has the details.

If Knurl ever closes unexpectedly, it writes a report to `%LOCALAPPDATA%\knurl\logs` and tells you where it is at the next start. Nothing is sent anywhere.

## Build and run

You need [Rust](https://rustup.rs). On Windows you also need the Visual Studio C++ Build Tools (the "Desktop development with C++" workload).

```sh
cargo run --release -- path/to/folder-or-file
```

With no argument, it reopens the last folder you had open, with its tabs. The Welcome page shows at startup; turn it off with its checkbox or `"workbench.startupEditor": "none"` in settings.json.

To build the Windows installer, the zip and their checksums (in `target\dist`), install [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`) and run:

```powershell
powershell -ExecutionPolicy Bypass -File script\package-windows.ps1
```

## Language servers

Knurl talks to the language servers you already have installed; it does not download any. It looks for them on your PATH:

| Language | Server (first one found is used) |
|---|---|
| Rust | `rust-analyzer` |
| TypeScript, TSX, JavaScript | `tsgo`, then `typescript-language-server` |
| Python | `basedpyright-langserver`, then `pyright-langserver` |
| Go | `gopls` |
| C, C++, Objective-C, Objective-C++ | `clangd` |
| Java | `jdtls` |
| Dart | `dart` |
| Kotlin | `kotlin-lsp`, then `kotlin-language-server` |
| Swift | `sourcekit-lsp` |
| C# | `csharp-ls`, then `OmniSharp` |
| Visual Basic | `OmniSharp` |
| F# | `fsautocomplete` |
| Ruby | `ruby-lsp`, then `solargraph` |
| PHP | `intelephense`, then `phpactor` |
| Scala | `metals` |
| Clojure | `clojure-lsp` |
| Groovy | `groovy-language-server` |
| Lua | `lua-language-server` |
| Perl | `perlnavigator` |
| R | `R` |
| Julia | `julia` |
| Haskell | `haskell-language-server-wrapper` |
| OCaml | `ocamllsp` |
| Elixir | `elixir-ls` |
| Erlang | `elp` |
| Gleam | `gleam` |
| Elm | `elm-language-server` |
| Zig | `zls` |
| Nim | `nimlangserver` |
| Crystal | `crystalline` |
| D | `serve-d` |
| Odin | `ols` |
| V | `v-analyzer` |
| Fortran | `fortls` |
| Ada | `ada_language_server` |
| Pascal | `pasls` |
| COBOL | `cobol-language-support` |
| Assembly | `asm-lsp` |
| Lisp | `racket` |
| MATLAB | `matlab-language-server` |
| Solidity | `nomicfoundation-solidity-language-server` |
| Verilog | `verible-verilog-ls`, then `svls` |
| VHDL | `vhdl_ls` |
| Shader | `glsl_analyzer` |
| Svelte | `svelteserver` |
| Vue | `vue-language-server` together with `typescript-language-server` |
| ReScript | `rescript-language-server` |
| CoffeeScript | `coffeesense-language-server` |
| JSON | `vscode-json-language-server` |
| CSS, SCSS, Less | `vscode-css-language-server` |
| HTML | `vscode-html-language-server` |
| YAML | `yaml-language-server` |
| TOML | `taplo` |
| XML | `lemminx` |
| Markdown | `marksman` |
| reStructuredText | `esbonio` |
| LaTeX | `texlab` |
| Typst | `tinymist` |
| GraphQL | `graphql-lsp` |
| Protocol Buffers | `buf`, then `protols` |
| Prisma | `prisma-language-server` |
| SQL | `sqls` |
| Bash | `bash-language-server` |
| Vim Script | `vim-language-server` |
| AWK | `awk-language-server` |
| Tcl | `tclsp` |
| Dockerfile | `docker-language-server`, then `docker-langserver` |
| Terraform | `terraform-ls`, then `tofu-ls` |
| Nix | `nixd`, then `nil` |
| CMake | `neocmakelsp`, then `cmake-language-server` |

The R, Julia and Racket servers are packages of their language (`languageserver`, `LanguageServer.jl` and `racket-langserver`), so those rows start the language itself. Another server for one of these languages can be used by setting `"languageServers.<server>.command"` and `args` (below). There is no server entry yet for Astro, PowerShell and Razor. The servers for Rust, Python, YAML and Vue are the ones tried so far; the others are set up as their documentation says.

Vue needs both servers: `npm install -g @vue/language-server typescript-language-server`. Vue's own looks after templates and styles, TypeScript's after the script and everything typed, with the plugin that comes with Vue's.

A language server runs code from the project (build scripts, macros, plugins), so servers start only in folders you trust. The first time you open a file in a new folder, Knurl asks; **Manage Workspace Trust** in the command palette trusts the folder later or stops trusting it (its servers stop at once); in an untrusted folder, clicking **Restricted Mode** in the status bar asks again. Trusted folders are kept in `trusted-folders.json` next to `settings.json`.

Settings (in settings.json):

- `"languageServers.enabled": false` turns them all off.
- `"languageServers.<server>.enabled": false` turns one off, for example `languageServers.tsgo.enabled` to use `typescript-language-server` instead.
- `"languageServers.<server>.command"` and `"languageServers.<server>.args"` run a different program (a name on your PATH or a full path).
- `"languageServers.<server>.initializationOptions"` is passed to the server as it starts.
- The servers' own VS Code settings work as they are, for example `"rust-analyzer.cargo.features": "all"`.
- `"editor.formatOnSave": true` formats a file when you save it with Ctrl+S (for one language only: `"[rust]": { "editor.formatOnSave": true }`). The server gets 1.5 seconds; the file is saved either way.
- `"editor.codeActionsOnSave": { "source.fixAll.eslint": "explicit", "source.organizeImports": "explicit" }` makes these fixes when you save with Ctrl+S, before formatting (`"never"` leaves a kind out; a language's own block adds to it). Fixes and formatting get 3 seconds together. A fix made this way can only change the file being saved.
- `"editor.inlayHints.enabled": "off"` hides inlay hints, and `"editor.occurrencesHighlight": false` turns off the highlights on the symbol under the cursor (both also per language). The `onUnlessPressed` and `offUnlessPressed` values act as `on` and `off` for now.

Renames and code actions that change files you have not opened edit them on disk (each change is checked before anything is written); files open in tabs change in the editor and stay unsaved, so you can look before saving, and one undo reverts each. Changes may also create, rename and delete files (renaming a Rust module renames its file, for example): every path must be inside the open folder, nothing is ever overwritten without the server asking, and anything removed goes to the Recycle Bin / Trash, after you confirm. Open files follow a rename. A server may change files on its own only while a command you chose is running on it.

A server that stops unexpectedly is restarted (at most 3 times in 5 minutes); **Restart Language Server** in the command palette restarts it by hand. A server with no open files left is stopped after 10 minutes.

## Source control

Source Control uses the `git` you already have installed (2.25 or newer, found on your PATH); it does not download one. Like language servers, git runs only in folders you trust, because a repository's config and hooks can run programs. In an untrusted folder the view says so and offers **Trust Folder**.

- **Clone:** Git: Clone (also in the File menu and on the Welcome page) takes an https or ssh address, or `owner/name` for GitHub, then the folder to put it in. The status bar shows the progress; click it to cancel. Unencrypted addresses, and ones with a password in them, are refused. Submodules are not cloned.
- The view shows the repository that contains the open folder and refreshes when files or the repository change (a commit or a checkout in a terminal, for example).
- Hover a file for Open, Discard, Stage or Unstage; click the group headers to stage or unstage everything. Discarding asks first.
- Commit commits what is staged; with nothing staged, it offers to stage everything first. Committing is refused while there are merge conflicts.
- Click the branch name (in the view or the status bar) to switch branches or create one. Pull, push and fetch use your git's own credentials and settings. A branch with no upstream is published to `origin` (or your only remote) after you confirm.
- The gutter bars compare the editor text with the staged version of the file, so they also show changes you have not saved. Click a bar (or press Alt+F3 / Shift+Alt+F3) to see the lines it replaced, with buttons to stage or revert that one change. Alt+F5 / Shift+Alt+F5 move between changes.
- Click a changed file to compare it side by side: unstaged changes compare the staged version with your file (which you can edit there, and the comparison follows as you type); staged changes compare the last commit with the staged version. Lines are lined up, and the words that changed are marked. The button in the comparison's header (or Compare: Toggle Inline View, setting `diffEditor.renderSideBySide`) shows it inline instead: one editor, with the removed lines in red above the lines that replaced them. Git: Open Changes does the same for the file you are editing; Open File goes back from a comparison to the file.
- Comparisons wrap long lines when word wrap is on (Alt+Z), with both sides still lined up. The collapse button in the header (or Compare: Toggle Collapse Unchanged Regions, setting `diffEditor.hideUnchangedRegions.enabled`) hides the lines far from any change, on both sides; click "⋯ N unchanged lines" to open one region.
- Stage Selected Ranges (Ctrl+K Ctrl+Alt+S) and Revert Selected Ranges (Ctrl+K Ctrl+R) act on the changes your cursors or selections touch. They work on whole changes, never on part of one. Staging writes only those changes into the staged version and keeps its line endings and encoding; it refuses (and says why) if the staged version changed meanwhile or can't be reproduced exactly.
- Unstage Selected Ranges (Ctrl+K Ctrl+N) works in a file's staged comparison (click it under Staged Changes), as does Unstage in the change peek there.
- Stash (with or without new files), apply or pop the latest stash or pick one, and drop stashes (dropping asks first). Unsaved edits are not part of a stash, and Stash says so before going on.
- Merge Branch, Abort Merge (asks first), Delete Branch (asks first when the branch has commits the current branch does not), and Undo Last Commit (its changes stay staged, its message returns to the box; asks first if it was pushed). The **⋯** button lists every Git command.
- Blame: who last changed the cursor's line shows after the line and in the status bar, for the file as you see it (edited lines say "Uncommitted changes"). Turn either off with Git: Toggle Git Blame Editor Decoration / Status Bar Item, or `git.blame.editorDecoration.enabled` and `git.blame.statusBarItem.enabled` in settings.json.
- File history: Git: View File History lists the commits that changed the active file, following renames; pick one to see what it changed, beside the version before it. Clicking the blame in the status bar opens the commit that last changed the cursor's line.
- Commit graph: Git: Show Commit Graph (or the graph button in Source Control) shows every branch, remote branch and tag with the lines between commits, newest first, loading more as you scroll. Click a commit to list the files it changed, and a file to see that change; right-click to copy the commit's id or message, make a branch or a tag there, check it out, cherry-pick it or revert it (Ctrl+C copies the selected commit's id). It reloads by itself when a commit, checkout or fetch moves a branch.
- Cherry-pick and revert make a new commit on the current branch; for a merge they take what it brought in. If files conflict, resolve them under Merge Changes, stage them and commit (or run Git: Abort Cherry-Pick or Revert). Checking out a commit puts you on no branch, and says so.
- Tags: Git: Create Tag (with an optional message), Delete Tag (asks first; only on this computer) and Push Tag (asks first).
- Every git command runs in the background with a time limit, and long ones can be cancelled. git never prompts in a hidden terminal: if it needs a password, set up a credential helper.

Not there yet: signing in to GitHub and publishing to it.

## Run Code

Run Code (Ctrl+Alt+N, the ▷ button above the editor, or Run > Run Code) runs the active file in a terminal tab of its own, using the compilers and interpreters you already have installed. With code selected, it runs only the selection. Stop Code Run (Ctrl+Alt+M, or the ■ button) stops it and everything it started; the next run replaces the previous one's terminal.

- **Languages:** Python, JavaScript and TypeScript (Node, Bun or Deno), Go, Rust, C and C++ (gcc or clang), Java, Kotlin, Scala, C#, F#, Visual Basic, Ruby, PHP, Perl, Lua, R, Dart, Swift, Julia, Haskell, Elixir, Erlang, Clojure, Zig, Nim, Crystal, D, Fortran, Groovy, OCaml, Lisp, Racket, Tcl, shell scripts and PowerShell. The first installed program is used: for Python, the folder's `.venv` or `venv` first.
- **Projects** run as a whole when the file belongs to one: Flutter apps and tests, Dart packages, Android apps (built, installed and started on the connected device), Gradle, Maven, Spring Boot, .NET, Go modules, Cargo, Swift packages, Zig, CMake, and web, React Native and Expo projects through their npm scripts. Only project files inside the open folder count. Flutter, Android, Gradle, Maven, .NET, Swift and CMake runs have been tested with stand-in programs, not yet with the real SDKs.
- **Compiled languages** are built and then run in the same terminal, so the compiler's messages and the program's output stay together, and the program can read what you type. Programs are built into Knurl's own folder (one per source file), never next to your code. A Rust file in a Cargo package runs with `cargo run` (`--bin NAME` for `src/bin/NAME.rs`).
- **Safety:** every step is a program and its arguments, never a shell command line, so nothing in a file name is ever interpreted, and batch files (`.cmd`, `.bat`) are never run (for Flutter, Gradle, Maven, Kotlin and npm on Windows, Knurl starts the program behind the batch file). Like debugging, Run Code works only in folders you trust. The file is saved first (`"runCode.saveFileBeforeRun": false` to run what is on disk).
- **Your own commands**, by VS Code language id or by extension, with VS Code's variables (`${file}`, `${fileDirname}`, `${fileBasename}`, `${fileBasenameNoExtension}`, `${fileExtname}`, `${workspaceFolder}`) and `${output}` for a compiled program's path:

```jsonc
"runCode.executorMap": {
    "python": ["python3", "-X", "utf8", "${file}"],
    ".scm": ["guile", "${file}"],
    "c": [["clang", "${file}", "-O2", "-o", "${output}"], ["${output}"]]
},
"runCode.cwd": "workspaceFolder"   // or "fileDirectory", the default
```

## Formatting with Prettier

Format Document (Shift+Alt+F), Format Selection and format on save use [Prettier](https://prettier.io) for JavaScript, TypeScript (and JSX/TSX), JSON, CSS, SCSS, Less, HTML, Vue, Markdown, YAML, GraphQL and Handlebars:

- when `"editor.defaultFormatter"` is `"esbenp.prettier-vscode"` (the VS Code extension's id, so your settings carry over) or `"prettier"`, for every language or in a `"[typescript]": { ... }` block;
- and for those languages when no language server can format and no other formatter is chosen.

The project's own Prettier (`npm install --save-dev prettier`) is used, or else a global one; it needs Node.js on your PATH. Your `.prettierrc` and `.prettierignore` apply. Prettier runs your configuration and plugins, which are code, so it works only in trusted folders. It formats the text in the editor (unsaved changes included), stops after 10 seconds, and changes only the lines that differ, as one undo step.

## Run and Debug

Knurl talks to debuggers through the Debug Adapter Protocol, the same one VS Code uses, and starts the debugger you already have installed; it does not download one. Debugging runs programs from the folder, so like language servers it works only in folders you trust.

- **Python** works out of the box with [debugpy](https://github.com/microsoft/debugpy) (`python -m pip install debugpy`): open a `.py` file and press F5, even without a launch.json. Set `"python"` in a configuration to choose the interpreter (a virtual environment, for example).
- **Rust, C and C++** use CodeLLDB (`"type": "lldb"`), `lldb-dap` or GDB 14+ (`"type": "gdb"`); **Go** uses Delve (`"type": "go"`); **Dart and Flutter** use the debugger in their SDK (`"type": "dart"`; F5 on a `.dart` file works without a launch.json); **JavaScript and TypeScript** (Node, Chrome, Edge) use js-debug (`"type": "node"`, `"chrome"` or `"msedge"`). The first time you debug JavaScript, Knurl asks whether to download it (1.3 MB, one fixed release checked against its SHA-256; also the command "Download the JavaScript Debugger"). Nothing is downloaded unless you say so. You can instead unpack `js-debug-dap` from [its releases](https://github.com/microsoft/vscode-js-debug/releases) in the `debug-adapters` folder beside your settings.json, or set `"debug.javascript.adapter"` to where it is. Node must be on your PATH. **.NET** uses netcoredbg (`"type": "coreclr"`) and **Kotlin** kotlin-debug-adapter (`"type": "kotlin"`). The others must be on your PATH. Of all these only Python's debugger has been tried with Knurl so far; js-debug has been tested with a stand-in that talks the way it does.
- **Configurations** live in `.vscode/launch.json`, in VS Code's format, so existing ones work. The gear in Run and Debug opens it, and makes one for the active file's language if there is none. Variables such as `${workspaceFolder}`, `${file}`, `${env:NAME}` and `${userHome}` are filled in; `${input:...}` questions are asked when it starts; `${command:pickProcess}` lists your running programs to attach to one; other `${command:...}` are answered by the extension whose debugger names them, if its program runs, and otherwise say so. `preLaunchTask` runs first (if it fails, you are asked whether to go on) and `postDebugTask` when the session ends.
- **Breakpoints** are kept between sessions and follow your edits. Right-click beside a line number for conditional and hit-count breakpoints and logpoints (a message with `{expressions}` that is printed instead of stopping). Breakpoints the debugger could not place are drawn hollow.
- **While stopped:** the Run and Debug view shows variables (expand to look inside), watch expressions, the call stack (click a frame to see its variables) and the exception filters the debugger offers. The Debug Console (Ctrl+Shift+Y) shows the program's output and evaluates what you type in the selected frame (Up and Down go through what you typed).
- A program that reads input runs in a terminal of its own (`"console": "integratedTerminal"`, debugpy's default); the terminal stays open after the program ends, so its output can be read.
- Ctrl+F5 runs without stopping at breakpoints. Shift+F5 stops the program; pressing it again when a program does not stop in 3 seconds ends it at once.
- **Several at once:** `"compounds"` in launch.json start several configurations together (with `"stopAll"`, stopping one stops all), and the + beside the debug buttons starts another. Processes a Python program starts, and JavaScript workers and tabs, get sessions of their own. The Call Stack lists them all; click one to look at it, and the debug buttons act on that one. Stop ends a session together with those it started.

Code that has no file on disk (Node.js internals, for example) opens in a read-only tab when the debugger can give its text.

## Tasks

Ctrl+Shift+B runs the folder's build task; Terminal > Run Task lists all of them. Tasks run programs from the folder, so they work only in folders you trust.

- **Your `.vscode/tasks.json`** is read in VS Code's format: `shell` and `process` tasks, `dependsOn` (in parallel or in sequence), groups and their defaults, `options`, per-system overrides, background tasks, `presentation.reveal`, `${...}` variables and `inputs` questions. `cargo`, `npm` and `cppbuild` tasks work too; tasks of other types come from extensions and are reported. Configure Tasks opens the file, and makes one if there is none.
- **Without a tasks.json**, the tasks a project already has are listed: Cargo, package.json scripts (npm, pnpm, Yarn, Bun), TypeScript, Go, .NET, Gradle, Maven, Dart and Flutter, CMake, and Makefile targets.
- **Each task has a terminal of its own**, reused when it runs again. Changed files are saved first. Terminate Task ends a running one.
- **Safety:** a plain command line is started directly, without a shell. Where a shell is needed, a file name or an answer put into its line is quoted, or refused if it could be read as a command. A `password` answer is typed as dots and left out of the line the terminal shows; the program still gets it on its command line, where other programs of yours can see it.

- **Problems**: errors and warnings a task prints are listed in the Problems view (Ctrl+Shift+M) until it runs again. Cargo, TypeScript, GCC/Clang, Go, .NET, Java/Kotlin, Dart/Flutter and ESLint are understood by themselves; `problemMatcher` in tasks.json chooses one of them by name or describes your own. A background task whose matcher has an `endsPattern` (such as `$tsc-watch`) counts as ready once its first round is done, so a debug session that depends on it waits for that.

Not there yet: matchers that come from VS Code extensions, patterns with look-ahead, and marking a task's problems in the text (they are only listed). A background task without an `endsPattern` counts as ready as soon as it has started.

## VS Code extensions

The Extensions view (Ctrl+Shift+X) finds extensions on [Open VSX](https://open-vsx.org), or installs a `.vsix` file you have ("…" at the top of the view). Typing filters what is installed; Enter searches Open VSX. Click an extension for its page.

- **What works:** color themes, file icon themes (click one on the page of its extension, or set `"workbench.iconTheme"` to its name) and snippets. Installing an extension converts them into Knurl's own format. The page lists what an extension brings, and what of it does not work.
- **Language servers of four extensions** work too: YAML (Red Hat), BasedPyright (Python), ESLint and Tailwind CSS IntelliSense. Only the server is kept, not the program around it. Nothing starts until you open such a file in a folder you trust; it stops 10 minutes after the last one is closed, and its memory is in the Processes view. A server you installed yourself is used first. They need Node.js 22.13 or later.
- **ESLint and Tailwind** run beside the file's own language server, and only in projects that use them (a settings file, or the package named in `package.json`); problems, completions, hovers and quick fixes of all are shown together. ESLint uses the project's own `eslint` package. Your `eslint.*` and `tailwindCSS.*` settings are followed, except `eslint.validate`, `eslint.workingDirectories` and `eslint.format.enable`. To fix ESLint's problems on save, see `editor.codeActionsOnSave` above. Not there yet: Tailwind's color swatches. To turn one off: `"languageServers.eslint": { "enabled": false }` (or `tailwindcss`).
- **Programs of other extensions** run if you turn on "Run Programs of Extensions" in the "…" menu of the Extensions view (`"extensions.runPrograms": true`). It is off by default: they need Node.js 22.13 or later, which takes memory (66 MB with markdownlint, Color Highlight and TODO Highlight running, all three tried and working). It starts only when an installed extension has something to do, in folders you trust. Their commands are in the command palette, their messages in the Output view under Extensions.
- **Views and menus:** trees that extensions add have a place of their own in the activity bar (there only when an extension has one), with their buttons, menus and welcome texts. Their entries are also in the right-click menus of the Explorer and the code, under the conditions the extension names.
- **What they may do:** read the open folder and write their own data; change files only through the editor. An extension that needs more says so in the Extensions view, where you can give it full access: then it can do everything your own programs can.
- **Tried and working with full access:** Live Server 5.7.10, from its status bar button and its menu entries.
- **Web pages** of extensions, such as chat panels, work on Windows, in tabs and in the side bar. Windows's own web view (WebView2, a part of Microsoft Edge) draws them. It is loaded when the first page opens and gone when the last one closes. A page shows files of its extension and the project, and has no network unless you gave the extension full access. The web view itself reports to Microsoft how it runs, as Windows is set up to; pages have no part in it. To have none: "Show Web Pages of Extensions" in the "…" menu, or `"extensions.webPages": false`. Tried: Kimi Code with full access, up to signing in. Pages whose extension can bring them back (`registerWebviewPanelSerializer`) come back after a restart, when their tab is first shown. Extensions' own editors of files (custom editors, such as a drawing or hex editor) open the files they are made for; "Reopen Editor With..." switches between them and Knurl's editor, and `workbench.editorAssociations` chooses one for good. Saving, undo and the unsaved dot work as in any tab, also for extensions with limits: Knurl writes the file the user saves for them, and nothing else.
- **Terminals and tasks:** an extension with full access can open terminals that run programs. Any extension can open a terminal it writes itself (a pseudoterminal): it runs nothing, shows what the extension writes (colors and all), and what you type there goes to that extension; its tab always starts with the extension's name, so it can't pass for your shell. Tasks of extensions are in Terminal > Run Task, also those an extension runs itself (`CustomExecution`), which run in such a terminal and end with the code the extension gives. A task that starts a program is asked about first, unless you started it through a command of an extension with full access. Tested with the test extension only, not yet with a real one.
- **Debuggers of extensions** run in Knurl's own debugger: breakpoints, stepping, variables and the Debug Console work as for the others. With limits, an extension may only complete configurations (its `resolveDebugConfiguration`, `${command:...}`); if it changed what starts, you are asked first and shown the configuration. Its debug adapter starts only if you gave it full access: the program its manifest names, one its code names (always a program with a list of arguments, never a command line), a port on this computer, or one written in JavaScript that runs in the extension. Without a launch.json, F5 on a file of its language lets the extension say what to debug, and the gear makes a launch.json from its configurations. Extensions hear of sessions and breakpoints; they may start and stop sessions (you are asked unless you are waiting on one with full access), and those with full access may send a session requests of their own. Not there: adapters on named pipes, `registerDebugAdapterTrackerFactory`, and the configurations an extension offers in the list of what to start (its "dynamic" ones). Tried only with an extension and an adapter we wrote for the tests, not yet with a published one.
- **What does not work:** editors that extensions make for some kinds of files, and signing in through extensions. The Extensions view says so when an extension asks for one of these. Where Knurl does the same job itself (Prettier, Code Runner, Claude Code, many languages), the view says so.
- **Safety:** unless you turn programs on, no code from an extension is run or stored except for those four servers. Servers and programs run under Node.js's permission model: they can read their own files and the open project (BasedPyright also Python's libraries), and can neither write files (programs: only their own data) nor start programs. Only YAML's may use the network. What remains: before Node.js has `--allow-net` (Node.js 22 does not) the network is closed by a script of ours that runs before the server, which stops ordinary code but is not a wall against code written to get around it; and ESLint and Tailwind run your project's own settings and plugins, which may bring machine code that no such limit holds, as when you run them in a terminal.
- **Why not Microsoft's Marketplace?** Its terms allow Microsoft's own products only.
- **Your own snippets:** "Snippets: Configure Snippets" in the command palette opens the file for the current language, in VS Code's format. You can copy your files from VS Code's `User/snippets` folder into the same folder.

## Plugins

Knurl has plugins of its own, apart from VS Code extensions. They are WebAssembly programs that add commands with shortcuts, formatters, status bar items, views in the side bar, and tools for AI agents. A plugin can also describe a language, which takes no code.

- **Install:** the "…" menu of the Extensions view → Install Plugin from Folder…. You see what the plugin brings and may do before you agree. There is no online list of plugins yet.
- **Safe by design:** a plugin gets the text of the document you use it on, and can change that text as one undo step. It can read files of the open folder only if it asked for that, you agreed, and you trust the folder. It never gets the network, other programs or files elsewhere. It is stopped after 5 seconds, and has at most 128 MB of memory.
- **No cost at rest:** plugins run in `knurl-plugin`, a small program that starts when a plugin is used and ends 30 seconds after the last use. Status bar items run only when you pause, never while you type. Languages run no plugin code at all.
- **Views:** lists and trees that plugins make, such as all TODO notes of the folder, are next to those of extensions in the activity bar. A plugin runs for them only while its view is open: when the file has rested after a change, or files of the folder have changed.
- **Tools for every agent:** Knurl's own agent, Claude Code and agents connected over ACP can use the tools of your plugins, from the next chat you start. Knurl's own agent does so without asking each time, because a plugin can't change anything; the others follow their own rules. Agents outside the editor get them with `knurl-agent mcp --dir <folder>`, an MCP server.
- **Your keys stay yours:** a plugin gets a shortcut only if the key is free. Change it in Keyboard Shortcuts.
- **As a formatter:** a plugin formats a language when no language server does, or when `"editor.defaultFormatter"` is its id.
- **Write one:** [docs/PLUGINS.md](docs/PLUGINS.md), two examples in Rust ([commands, a formatter and a tool](examples/plugins/text-tools), [views](examples/plugins/todo-list)), and [one without code](examples/plugins/just-language).

## Coding agents in the editor

The panel on the right (Ctrl+Alt+B) runs a coding agent you have installed and shows its work: its thinking, plan, the files it reads, the changes it proposes as diffs, and its questions before it edits a file or runs a command.

| Agent | Program found on PATH | How Knurl talks to it |
| --- | --- | --- |
| Knurl Agent | `knurl-agent` (installed next to the editor; started as `knurl-agent acp`) | ACP. Set up in the panel: Set Up picks a provider, a model and the key |
| Claude Code | `claude` (also found in `~/.local/bin`, or inside the Claude Code extension for VS Code, which shares that extension's sign-in) | natively, through its own stream-json interface: no adapter |
| Claude Code (ACP adapter) | `claude-agent-acp` | ACP, for those who already use the adapter |
| OpenCode | `opencode` (started as `opencode acp`) | ACP |
| Gemini CLI | `gemini` (started as `gemini --acp`) | ACP |
| Codex | `codex-acp` | ACP |

- **Safety:** an agent starts only when you click Start, in a folder you trust. Its questions appear in the panel; Stop cancels the turn and every waiting question.
  - ACP agents read and write files through the editor: only inside the folder, never in `.git`. A write is one undo step, and it is refused over your unsaved changes.
  - Claude Code works on files itself, under its own rules. Before it edits a file or runs a command, it asks in the panel. "Allow for this session" lasts for that conversation only and is never written to a settings file. A change outside the folder is marked as such.
  - Modes for Claude Code: Ask, Accept edits, Plan, and Auto when your account and model offer it. For Knurl Agent: Ask (read-only) and Agent (changes files after you allow each kind of change).
  - Commands of Knurl Agent (Windows only so far, off until you set it up): "Agent: Set Up Command Sandbox" in the command palette creates a Windows account of its own for them, which needs an administrator once. New chats can then run programs, such as your tests, and ask you before each one with the whole command. "Allow this exact command for this session" covers that command with those arguments and nothing else. A command can change files in the project except in `.git`, and can't open internet connections. It can still read files that every account on the PC may read, and look up internet names, which could carry a little data out. Programs installed for your user only are closed to commands until you open their folder for reading with "Agent: Let Commands Read Folders" ("Agent: Close Folders to Commands" takes it back); choose folders of programs only, since what a command reads can reach the AI model. Rust's compiler does not run in the sandbox yet, even so. "Agent: Command Sandbox Status" shows whether it is set up and which folders are open, and "Agent: Remove Command Sandbox" undoes it; do that before you uninstall Knurl, because the uninstaller leaves the account in place.
- **Claude Code, signed in from the panel:** if you are not signed in, the panel shows Sign In (Claude subscription or Anthropic Console). It opens Anthropic's page in your browser; if the browser cannot hand the result back, paste the code it shows. Claude Code does the sign-in and keeps it, so the terminal and the VS Code extension share it; Knurl never sees or stores it.
  - Pick the model and effort beside the message box. Type `/` for Claude Code's commands and your own skills; `/clear`, `/model`, `/effort`, `/login` and `/logout` work in the panel itself.
  - When Claude asks a question, it appears as a card with choices; you can also write your own answer.
  - Write the next message while Claude works: it is sent when the turn ends. Paste a picture to attach it.
- **Several chats at once:** the + button beside the tabs opens another chat (up to 8), each with an agent of its own. A mark on the tab shows which one works, waits for your answer or is done.
- **A chat in its own copy of the project** (the branch button beside +, or "New Chat in Its Own Copy of the Project" in the command palette) lets agents change the same files without getting in each other's way. The copy is a Git worktree on a branch `agent/copy-N`, kept in your local data folder. Needs a Git repository with at least one commit.
  - It starts from your last commit. Uncommitted changes and ignored files, such as installed packages, are not in it.
  - **Review Changes** lists what changed; click a file to see its diff. **Bring In** merges it into your branch without committing: look at it in Source Control, then commit, or take it back with Abort Merge. **Delete Copy** removes the folder and its branch, and asks first.
  - **Have It Checked** lets another agent, which has not seen how the work came about, look for mistakes in the changes. What it finds is listed, and you can send it to the agent that did the work.
  - A copy is not a sandbox: the agent runs with your permissions, and asks as usual.
- **A task shared between agents** (the third button beside the tabs, or "Share a Task Between Agents" in the command palette): one agent splits the task into up to five parts and shows them to you. The ones you start are done at the same time (three at once), each in its own copy, checked by another agent and repaired once. **Put Together** merges the finished parts in one more copy for you to review and bring in.
  - It costs several times what one chat does, and most tasks are done better by one agent. It is worth it when the parts are in different files. We have not measured how much it helps.
  - Agents ask you before they change files or run commands. You can allow changes to files in their copies for the task (for Claude Code that includes simple file commands such as `mkdir`); running programs still asks.
- **Answers** are shown as Markdown: headings, lists, task lists, tables, quotes and code blocks with a Copy button. A link to a file in the folder opens it in the editor (at the line, for `file.rs#L12` or `file.rs:12`); a web link opens in your browser, and shows its address when you rest the mouse on it. Only `http`, `https` and file links are followed; images are not loaded and HTML is shown as text.
- **Knurl Agent setup:** Set Up on its card asks for a provider, a model, an endpoint (for `custom`) and the API key. The key goes straight to `knurl-agent`, which keeps it in the system's credential store (piped, never on a command line); the editor never holds it in a file or a log, and the key field shows dots and cannot be copied. The rest is saved as settings:

```jsonc
"agent.knurl.provider": "openrouter",        // anthropic, openrouter, deepseek, ollama or custom
"agent.knurl.model": "z-ai/glm-5.3",
"agent.knurl.baseUrl": "https://example.com/v1", // custom only: https, or http on this computer
"agent.knurl.contextWindow": 131072,         // tokens; only for a model Knurl does not know
"agent.knurl.maxCost": 2.5                   // US dollars; a conversation stops there
```

- **Context and cost:** beside Send, the panel shows how full the model's context window is and what the conversation has cost ("26% context · $0.045"; rest the mouse on it for the numbers). It is shown for agents that report it. For Claude Code only the context is shown, since a subscription has no price per message. Knurl Agent knows the limits and prices of Claude and DeepSeek models, and asks OpenRouter for those of its models. The cost is worked out from published prices, so your provider's bill is what counts. For Knurl Agent, click it (or send `/context`) to see what takes up the space, down to the largest files read; `/compact` replaces the older part of the conversation by a summary.

- **Settings:** change a known agent or add your own with `agent.servers`. For Claude Code and Knurl Agent, `args` are added after the ones Knurl needs:

```jsonc
"agent.servers": {
    "claude-code": { "args": ["--model", "sonnet"] },
    "opencode": { "command": "C:\\tools\\opencode.exe" },
    "my-agent": { "name": "My Agent", "command": "my-agent", "args": ["--acp"], "env": { "LOG": "debug" } }
}
```

- **Edit with AI** (Ctrl+I): select lines (or just put the cursor on one), say how they should change, and see the change as a diff right under them. Nothing in the file changes until you accept it (Ctrl+Enter); Undo takes it back. It uses Knurl Agent's provider and model, and sends the lines, up to 200 lines around them, the file's name and its language. It has no tools and sees nothing else. `maxCost` limits each edit by itself when the model's price is known.
- **Attach** a file from the folder (the + button, or "Attach File to Agent Message..." in the command palette) or the editor's selection (Ctrl+Alt+K, as in the Claude Code extension) to your next message. A file is sent as a reference that the agent reads itself, under its usual rules; a selection is sent as the editor shows it, unsaved changes included (at most 128 KB).
- **Continue a conversation:** for Claude Code, the agent list shows the conversations saved for this folder (also those from the terminal or the VS Code extension), with Claude Code's titles. Picking one shows what was said and continues it (`claude --resume`). Only Claude Code's saved conversations are read, and only the newest 16 MB of one. Knurl Agent's conversations come back where the editor keeps them (the chat of a part of a shared task, "Open Its Chat"): it reads its own log again, shows what was said and goes on from it, in the same folder only.

## The agent (command line, early)

Our own agent runs in the editor panel (as Knurl Agent, above) or in a terminal. It reads, searches and edits files in one folder, and asks before every change. On Windows it can also run programs, once the command sandbox is set up (above, or `knurl-sandbox setup`), and asks before each one.

```sh
cargo build --release -p agent-cli
knurl-agent key set --provider openrouter          # typed without echo, kept in the system's credential store
knurl-agent -p openrouter -m z-ai/glm-5.3 "where is the config loaded?"
knurl-agent -p deepseek -m deepseek-flash --mode agent   # a conversation that may change files
```

- **Providers:** `anthropic`, `openrouter`, `deepseek`, `ollama`, or `custom` with `--base-url` for any OpenAI-compatible endpoint. A provider's key is only ever sent to that provider.
- **In an editor:** `knurl-agent acp -p NAME -m ID` speaks the Agent Client Protocol on standard input and output, so Knurl's panel or any other ACP client can drive it. Each conversation is logged like a terminal one.
- **Keys:** come from the provider's environment variable (`OPENROUTER_API_KEY` and so on) or from Windows Credential Manager, the macOS keychain or the Linux Secret Service. They are never written to a file.
- **Modes:** `ask` (the default) is read-only. In `agent` mode, each kind of change is approved with `y` (once), `a` (for the session) or `n`, and you can type a reason instead. Without a terminal to ask on, changes are refused.
- **Sessions:** every session is logged under your local data folder and can be continued with `--resume FILE`. Behind an editor (`knurl-agent acp`), a session's id is its log's name, and the editor loads it again with ACP's `session/load`.
- **Context and cost:** after each answer you see its tokens, how full the context window is and what the session has cost. `--max-cost USD` stops a session at that cost (it needs a model whose price is known), and `--context-window N` gives the window of a model that is not known; without it, 32,768 tokens are assumed.
- **Long conversations:** before a conversation outgrows the model's context window, the model summarizes its older part and the agent goes on from the summary and the newest messages. `/compact` does it now. The session's log keeps everything that was said.
- **Ctrl+C** cancels the running answer; at the prompt it quits.
- **Output:** the answer goes to standard output and everything else to standard error. Model output is cleaned of terminal escape sequences before it is shown.

## Keyboard shortcuts

Knurl uses VS Code's default shortcuts and command IDs, so your muscle memory carries over.

- **See and change them:** Ctrl+K Ctrl+S opens the Keyboard Shortcuts editor (search; double-click a row or press Enter to record a new shortcut).
- **Edit the file:** your `keybindings.json` uses VS Code's format, so you can paste entries from VS Code. Put `-` before a command to remove a default. Changes apply when you save.
- **Conditions:** `"when"` works as in VS Code (`&&`, `||`, `!`, `==`, `!=`, `<`, `>`, `=~ /pattern/`, parentheses), for example `"when": "editorTextFocus && resourceExtname == .md"`. Where a condition does not hold, the key does what it did before. The names it knows cover what has the focus (`editorTextFocus`, `terminalFocus`, `filesExplorerFocus`, ...), the active file (`resourceFilename`, `resourceExtname`, `editorLangId`, ...), what is open (`sideBarVisible`, `panelVisible`, `findWidgetVisible`, ...), debugging (`inDebugMode`, `debugState`) and the system (`isWindows`, `isMac`, `isLinux`). Others, such as `config.` settings and those of extensions, count as not set; the Keyboard Shortcuts editor lists them.
- **Defaults:** Help > Open Default Keyboard Shortcuts lists every one.

The file lives in your configuration folder (`knurl --user-data-dir FOLDER` uses another one, for a second profile; by default `%APPDATA%\knurl` on Windows, `~/Library/Application Support/knurl` on macOS, `~/.config/knurl` on Linux), next to `settings.json`.

## Contributing

Contributions are welcome. Please open an issue before starting large changes. Run `cargo test` and `cargo clippy` before sending a pull request.

Reviewing the code, also with an AI model? [docs/REVIEW_GUIDE.md](docs/REVIEW_GUIDE.md) has a map of the code, the rules, the trust boundaries and the format for findings.

Parts of this project were written with help from an AI assistant.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.

The Windows packages contain `THIRD-PARTY-LICENSES.txt` with the licenses of every library built in. How releases are built and signed, and who may approve one: [docs/CODE_SIGNING.md](docs/CODE_SIGNING.md).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this project, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
