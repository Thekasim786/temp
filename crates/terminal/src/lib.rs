//! The integrated terminal, without any UI.
//!
//! A shell runs in a pseudo-terminal (ConPTY on Windows). A reader thread parses its
//! output into the screen state as it arrives, and the UI draws a [`Screen`] snapshot of
//! the visible rows when it is woken. Nothing here blocks the caller: input is queued
//! to the reader thread, and the UI is woken at most once until it has caught up.
//!
//! A *pseudoterminal* ([`Terminal::pseudo`]) runs no program: what it shows is written to
//! it ([`Terminal::feed`], a VS Code extension's `Pseudoterminal`), parsed on a thread of
//! its own, and what is typed into it is handed back ([`Updates::input`]). Its output gets
//! exactly the same emulator and the same refusals as a program's (no clipboard, titles
//! cleaned), and every queue on the way is bounded.

mod color;
mod input;
#[cfg(windows)]
mod linger;
pub mod shell;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::CursorShape;
use anyhow::{Context as _, Result};

pub use alacritty_terminal::vte::ansi::Rgb;
pub use color::Palette;
pub use input::{
    Mods, MouseAction, MouseButton, encode_key, encode_mouse, encode_paste, paste_runs_commands,
};
pub use shell::Shell;

/// Scrollback is capped so a runaway program cannot use unbounded memory.
pub const MAX_SCROLLBACK: usize = 100_000;
pub const DEFAULT_SCROLLBACK: usize = 10_000;
/// Longest window title kept from a program.
const MAX_TITLE_CHARS: usize = 120;
/// Largest piece of output a pseudoterminal takes at once, in bytes.
pub const MAX_FEED: usize = 64 * 1024;
/// Most pieces waiting to be parsed: what is written beyond is refused, never kept.
const FEED_QUEUE: usize = 32;
/// Most bytes typed into a pseudoterminal that wait for the UI to hand them on; a larger
/// paste is dropped whole rather than cut.
pub const MAX_PENDING_INPUT: usize = 1024 * 1024;
/// Largest size a pseudoterminal's writer may fix it at.
pub const MAX_FIXED_COLS: u16 = 1000;
pub const MAX_FIXED_ROWS: u16 = 500;

/// How to start a terminal.
pub struct Options {
    pub shell: Shell,
    pub cwd: Option<PathBuf>,
    pub scrollback: usize,
    pub cols: u16,
    pub rows: u16,
    /// Cell size in pixels, reported to programs that ask (some image tools do).
    pub cell_width: u16,
    pub cell_height: u16,
    /// Variables set for the program, on top of Knurl's own environment (a
    /// debugger's `runInTerminal` asks for some).
    pub env: Vec<(String, String)>,
}

/// How to open a pseudoterminal.
pub struct PseudoOptions {
    /// What it is called where a shell's name would be.
    pub name: String,
    pub scrollback: usize,
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

/// What changed since the UI last looked, besides the screen.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Updates {
    /// The program set (`Some`) or reset (`None`) the title.
    pub title: Option<Option<String>>,
    pub bell: bool,
    /// The shell (or program) exited and all its output was read, with its exit code
    /// if known.
    pub exited: Option<Option<i32>>,
    /// Pseudoterminals only: what was typed, and the emulator's answers to questions the
    /// output asked (cursor position, colors), in order, for whoever writes to it.
    pub input: Vec<u8>,
    /// Pseudoterminals only: its new size in cells, for whoever writes to it.
    pub resized: Option<(u16, u16)>,
}

/// Why output was not taken by a pseudoterminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedError {
    /// More than [`MAX_FEED`] bytes at once.
    TooLarge,
    /// It has not parsed what came before yet.
    Behind,
    /// It was closed, or it is no pseudoterminal.
    Closed,
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "too much output at once",
            Self::Behind => "the terminal has not shown what came before yet",
            Self::Closed => "the terminal is closed",
        })
    }
}

/// What the parsing thread of a pseudoterminal is given.
enum Fed {
    Output(Vec<u8>),
    /// Everything before was shown: it ends, with this exit code.
    End(Option<i32>),
}

/// The writing end of a pseudoterminal.
struct Feeder {
    tx: SyncSender<Fed>,
    /// It was closed: nothing more is taken.
    closed: AtomicBool,
    /// How it ends when the queue was too full to say it in order: the thread stops at
    /// the next piece instead.
    forced: Arc<Mutex<Option<Option<i32>>>>,
}

/// State shared with the reader thread.
struct Shared {
    wake: Box<dyn Fn() + Send + Sync>,
    /// A wake is pending; further events do not wake the UI again until it catches up.
    woken: AtomicBool,
    sender: OnceLock<EventLoopSender>,
    /// The exit code, kept from the moment the program exits until its last output has
    /// been read (when the exit is reported).
    code: Mutex<Option<i32>>,
    size: Mutex<WindowSize>,
    palette: Mutex<Palette>,
    updates: Mutex<Updates>,
    /// A pseudoterminal: input is kept for the UI instead of going to a program.
    pseudo: bool,
}

impl Shared {
    fn new(wake: Box<dyn Fn() + Send + Sync>, size: WindowSize, pseudo: bool) -> Self {
        Self {
            wake,
            woken: AtomicBool::new(false),
            sender: OnceLock::new(),
            code: Mutex::new(None),
            size: Mutex::new(size),
            palette: Mutex::new(Palette::default()),
            updates: Mutex::new(Updates::default()),
            pseudo,
        }
    }

    fn wake(&self) {
        if !self.woken.swap(true, Ordering::AcqRel) {
            (self.wake)();
        }
    }

    fn write(&self, bytes: Vec<u8>) {
        if let Some(sender) = self.sender.get() {
            // Fails only when the shell has exited, when there is nothing to write to.
            let _ = sender.send(Msg::Input(Cow::Owned(bytes)));
        } else if self.pseudo {
            self.update(|u| {
                // Whole or not at all: half a key sequence would be another key.
                if u.input.len() + bytes.len() <= MAX_PENDING_INPUT {
                    u.input.extend_from_slice(&bytes);
                }
            });
        }
    }

    fn update(&self, f: impl FnOnce(&mut Updates)) {
        f(&mut self.updates.lock().unwrap_or_else(|p| p.into_inner()));
        self.wake();
    }
}

#[derive(Clone)]
struct Listener(Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let shared = &self.0;
        match event {
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => shared.wake(),
            Event::Title(title) => {
                let title = sanitize_title(&title);
                shared.update(|u| u.title = Some(Some(title)));
            }
            Event::ResetTitle => shared.update(|u| u.title = Some(None)),
            Event::Bell => shared.update(|u| u.bell = true),
            // The reader still drains the program's last output after this; the exit is
            // reported once that is done (`Exit`), so nothing it printed comes later.
            Event::ChildExit(status) => {
                *shared.code.lock().unwrap_or_else(|p| p.into_inner()) = status.code();
            }
            Event::Exit => {
                let code = shared.code.lock().unwrap_or_else(|p| p.into_inner()).take();
                shared.update(|u| u.exited = Some(code));
            }
            // Answers to a program's questions (cursor position, device attributes...).
            Event::PtyWrite(text) => shared.write(text.into_bytes()),
            Event::ColorRequest(index, format) => {
                let rgb = shared
                    .palette
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .for_query(index);
                shared.write(format(rgb).into_bytes());
            }
            Event::TextAreaSizeRequest(format) => {
                let size = *shared.size.lock().unwrap_or_else(|p| p.into_inner());
                shared.write(format(size).into_bytes());
            }
            // Programs may not read or write the clipboard (OSC 52 is turned off in the
            // config; these never arrive, and are ignored if they do).
            Event::ClipboardStore(..) | Event::ClipboardLoad(..) => {}
        }
    }
}

/// Keeps printable characters of a title, up to a sane length.
fn sanitize_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_CHARS)
        .collect()
}

/// A running terminal. Dropping it ends the shell.
pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<Shared>,
    pub shell: Shell,
    cols: u16,
    rows: u16,
    /// The shell's process id, and its tree for measuring (never for killing: the
    /// shell ends when the pseudo-terminal closes).
    process: Option<(u32, procs::ProcessTree)>,
    /// A pseudoterminal's writing end.
    feeder: Option<Feeder>,
    /// The size the view asked for last; it differs from `cols`/`rows` while the writer
    /// of a pseudoterminal fixes its size.
    wanted: (u16, u16),
    fixed: Option<(u16, u16)>,
    cell: (u16, u16),
}

/// Mode flags the UI needs for input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    /// The program wants mouse clicks (and wheel) reported.
    pub mouse: bool,
    /// ... including movement with a button held.
    pub mouse_drag: bool,
    pub sgr_mouse: bool,
    pub alt_screen: bool,
    /// In the alternate screen, the wheel should act as arrow keys.
    pub alternate_scroll: bool,
    pub focus_reports: bool,
}

/// How to extend a selection while dragging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectKind {
    Simple,
    /// Whole words (double click).
    Word,
    /// Whole lines (triple click).
    Line,
}

/// Most rows [`Output::lines`] reads, from the end.
const MAX_OUTPUT_ROWS: usize = 10_000;

/// What a terminal shows and has scrolled away, as text.
pub struct Output(Arc<FairMutex<Term<Listener>>>);

impl Output {
    /// The last lines, without spaces at their ends; rows a long line was wrapped into
    /// are one line. Takes a moment: call it off the UI thread.
    pub fn lines(&self) -> Vec<String> {
        text_lines(&self.0.lock(), MAX_OUTPUT_ROWS)
    }
}

fn text_lines<T>(term: &Term<T>, max_rows: usize) -> Vec<String> {
    let grid = term.grid();
    let bottom = grid.bottommost_line().0;
    let first = grid.topmost_line().0.max(bottom + 1 - max_rows as i32);
    let mut lines = Vec::new();
    let mut line = String::new();
    for row in first..=bottom {
        let row = &grid[Line(row)];
        let mut wrapped = false;
        for cell in row {
            wrapped = cell.flags.contains(Flags::WRAPLINE);
            let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
            if !cell.flags.intersects(spacer) {
                line.push(if cell.c == '\t' { ' ' } else { cell.c });
            }
        }
        if !wrapped {
            line.truncate(line.trim_end().len());
            lines.push(std::mem::take(&mut line));
        }
    }
    if !line.is_empty() {
        lines.push(line.trim_end().to_owned());
    }
    lines
}

impl Terminal {
    /// Starts `options.shell`. `wake` is called (from another thread) when there is
    /// something new to draw; it is not called again until [`Terminal::take_updates`].
    pub fn spawn(options: Options, wake: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let cols = options.cols.max(2);
        let rows = options.rows.max(1);
        let size = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: options.cell_width.max(1),
            cell_height: options.cell_height.max(1),
        };
        let shared = Arc::new(Shared::new(Box::new(wake), size, false));
        let term = Term::new(
            config(options.scrollback),
            &GridSize { cols, rows },
            Listener(shared.clone()),
        );
        let term = Arc::new(FairMutex::new(term));

        let mut env = HashMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "knurl".into());
        env.insert(
            "TERM_PROGRAM_VERSION".into(),
            env!("CARGO_PKG_VERSION").into(),
        );
        env.extend(options.env);
        let pty_options = tty::Options {
            shell: Some(tty::Shell::new(
                options.shell.program.to_string_lossy().into_owned(),
                options.shell.args.clone(),
            )),
            working_directory: options.cwd.filter(|d| d.is_dir()),
            drain_on_exit: true,
            env,
            // Arguments are quoted by the C runtime's rules, never joined into a string
            // that a shell would interpret.
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&pty_options, size, 0)
            .with_context(|| format!("could not start {}", options.shell.program.display()))?;
        // Read while the pseudo-terminal still holds the shell, so its id is live.
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map(|p| p.get());
        #[cfg(unix)]
        let pid = Some(pty.child().id());
        let process = pid.map(|pid| (pid, procs::ProcessTree::adopt(pid)));
        #[cfg(windows)]
        let pty = linger::Linger::new(pty);
        let event_loop = EventLoop::new(term.clone(), Listener(shared.clone()), pty, true, false)
            .context("could not start the terminal reader")?;
        let _ = shared.sender.set(event_loop.channel());
        // The thread ends when the shell exits or on shutdown; it is never joined from the
        // UI thread, because closing a pseudo-console can wait for its output to drain.
        event_loop.spawn();
        Ok(Self {
            term,
            shared,
            shell: options.shell,
            cols,
            rows,
            process,
            feeder: None,
            wanted: (cols, rows),
            fixed: None,
            cell: (size.cell_width, size.cell_height),
        })
    }

    /// Opens a pseudoterminal: no program, only what is [`fed`](Self::feed) to it. Its
    /// output is parsed on a thread of its own, which ends when it is closed or dropped.
    pub fn pseudo(options: PseudoOptions, wake: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let cols = options.cols.max(2);
        let rows = options.rows.max(1);
        let size = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: options.cell_width.max(1),
            cell_height: options.cell_height.max(1),
        };
        let shared = Arc::new(Shared::new(Box::new(wake), size, true));
        let term = Term::new(
            config(options.scrollback),
            &GridSize { cols, rows },
            Listener(shared.clone()),
        );
        let term = Arc::new(FairMutex::new(term));
        let (tx, rx) = std::sync::mpsc::sync_channel(FEED_QUEUE);
        let forced = Arc::new(Mutex::new(None));
        let (thread_term, thread_shared, thread_forced) =
            (term.clone(), shared.clone(), forced.clone());
        std::thread::Builder::new()
            .name("pseudoterminal".into())
            .spawn(move || parse_fed(rx, &thread_term, &thread_shared, &thread_forced))
            .context("could not start the terminal's reader")?;
        Ok(Self {
            term,
            shared,
            shell: Shell {
                name: options.name,
                program: PathBuf::new(),
                args: Vec::new(),
            },
            cols,
            rows,
            process: None,
            feeder: Some(Feeder {
                tx,
                closed: AtomicBool::new(false),
                forced,
            }),
            wanted: (cols, rows),
            fixed: None,
            cell: (size.cell_width, size.cell_height),
        })
    }

    /// Whether it is a pseudoterminal.
    pub fn is_pseudo(&self) -> bool {
        self.feeder.is_some()
    }

    /// Shows output written to a pseudoterminal. Never blocks: what can't be queued is
    /// refused, and the writer is expected to wait until a piece was taken before it
    /// sends the next.
    pub fn feed(&self, bytes: Vec<u8>) -> Result<(), FeedError> {
        let feeder = self.feeder.as_ref().ok_or(FeedError::Closed)?;
        if bytes.len() > MAX_FEED {
            return Err(FeedError::TooLarge);
        }
        if feeder.closed.load(Ordering::Acquire) {
            return Err(FeedError::Closed);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        feeder.tx.try_send(Fed::Output(bytes)).map_err(|e| match e {
            TrySendError::Full(_) => FeedError::Behind,
            TrySendError::Disconnected(_) => FeedError::Closed,
        })
    }

    /// Ends a pseudoterminal once what was fed before is shown; its exit is reported as a
    /// program's. Only the first end counts. Does nothing for a program's terminal.
    pub fn close(&self, code: Option<i32>) {
        let Some(feeder) = &self.feeder else {
            return;
        };
        if feeder.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(TrySendError::Full(_)) = feeder.tx.try_send(Fed::End(code)) {
            // The thread finds the end after the next piece instead.
            *feeder.forced.lock().unwrap_or_else(|p| p.into_inner()) = Some(code);
        }
    }

    /// Fixes a pseudoterminal's size, whatever the view's (`None`: the view's again), as
    /// its writer may. Bounded; does nothing for a program's terminal.
    pub fn fix_size(&mut self, size: Option<(u16, u16)>) {
        if self.feeder.is_none() {
            return;
        }
        self.fixed =
            size.map(|(cols, rows)| (cols.clamp(2, MAX_FIXED_COLS), rows.clamp(1, MAX_FIXED_ROWS)));
        let (cols, rows) = self.wanted;
        let (width, height) = self.cell;
        self.apply_size(cols, rows, width, height);
    }

    /// The shell's process id, if known.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|(pid, _)| *pid)
    }

    /// A meter for the shell and the programs it started.
    pub fn meter(&self) -> Option<procs::Meter> {
        self.process.as_ref().map(|(pid, tree)| tree.meter(*pid))
    }

    /// Ends the program and everything it started (Stop Code Run). Its exit is reported
    /// as usual. A pseudoterminal ends without an exit code.
    pub fn stop(&self) {
        if let Some((pid, tree)) = &self.process {
            tree.terminate(*pid);
        }
        self.close(None);
    }

    /// Sends input (keys, pastes) to the shell.
    pub fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.shared.write(bytes);
        }
    }

    /// Clears the pending-wake flag and returns what changed besides the screen.
    pub fn take_updates(&self) -> Updates {
        self.shared.woken.store(false, Ordering::Release);
        std::mem::take(
            &mut *self
                .shared
                .updates
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    /// Sets the colors used for drawing and for answering color queries.
    pub fn set_palette(&self, palette: Palette) {
        *self
            .shared
            .palette
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = palette;
    }

    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// The size the view asked for last: [`size`](Self::size) unless a pseudoterminal's
    /// writer fixed it.
    pub fn wanted_size(&self) -> (u16, u16) {
        self.wanted
    }

    /// Resizes the screen and tells the shell (a pseudoterminal's writer, through
    /// [`Updates::resized`]). Does nothing if the size is unchanged.
    pub fn resize(&mut self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        self.wanted = (cols.max(2), rows.max(1));
        self.cell = (cell_width, cell_height);
        self.apply_size(cols, rows, cell_width, cell_height);
    }

    fn apply_size(&mut self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        let (cols, rows) = self.fixed.unwrap_or((cols.max(2), rows.max(1)));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let size = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: cell_width.max(1),
            cell_height: cell_height.max(1),
        };
        *self.shared.size.lock().unwrap_or_else(|p| p.into_inner()) = size;
        self.term.lock().resize(GridSize { cols, rows });
        if let Some(sender) = self.shared.sender.get() {
            let _ = sender.send(Msg::Resize(size));
        } else if self.shared.pseudo {
            self.shared.update(|u| u.resized = Some((cols, rows)));
        }
    }

    pub fn modes(&self) -> Modes {
        let mode = *self.term.lock().mode();
        Modes {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse: mode.intersects(TermMode::MOUSE_MODE),
            mouse_drag: mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
            sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
            focus_reports: mode.contains(TermMode::FOCUS_IN_OUT),
        }
    }

    /// Scrolls the view through the scrollback (positive is up, into the history).
    pub fn scroll_lines(&self, lines: i32) {
        if lines != 0 {
            self.term.lock().scroll_display(Scroll::Delta(lines));
        }
    }

    pub fn scroll_page(&self, up: bool) {
        self.term
            .lock()
            .scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
    }

    pub fn scroll_to_top(&self) {
        self.term.lock().scroll_display(Scroll::Top);
    }

    pub fn scroll_to_bottom(&self) {
        self.term.lock().scroll_display(Scroll::Bottom);
    }

    /// Drops the scrollback and asks the shell to redraw its prompt at the top. A
    /// pseudoterminal has no shell to ask: its screen is cleared here.
    pub fn clear(&self) {
        {
            let mut term = self.term.lock();
            term.grid_mut().clear_history();
            term.scroll_display(Scroll::Bottom);
        }
        match &self.feeder {
            // In order with its output; a full queue keeps the screen as it is.
            Some(feeder) => {
                let _ = feeder.tx.try_send(Fed::Output(b"\x1b[H\x1b[2J".to_vec()));
            }
            // Ctrl+L: shells clear the screen and redraw the prompt, keeping the typed line.
            None => self.write(vec![0x0c]),
        }
    }

    /// The grid point under view cell (`row`, `col`).
    fn point(&self, term: &Term<Listener>, row: usize, col: usize) -> Point {
        let offset = term.grid().display_offset() as i32;
        let last_col = term.grid().columns().saturating_sub(1);
        let last_row = term.grid().screen_lines().saturating_sub(1);
        Point::new(
            Line(row.min(last_row) as i32 - offset),
            Column(col.min(last_col)),
        )
    }

    /// Starts a selection at a view cell; `right_half` is whether the click was on the
    /// right half of the cell.
    pub fn select_start(&self, row: usize, col: usize, right_half: bool, kind: SelectKind) {
        let mut term = self.term.lock();
        let point = self.point(&term, row, col);
        let ty = match kind {
            SelectKind::Simple => SelectionType::Simple,
            SelectKind::Word => SelectionType::Semantic,
            SelectKind::Line => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(ty, point, side(right_half)));
    }

    /// Extends the selection to a view cell (while dragging).
    pub fn select_update(&self, row: usize, col: usize, right_half: bool) {
        let mut term = self.term.lock();
        let point = self.point(&term, row, col);
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side(right_half));
        }
    }

    pub fn select_all(&self) {
        let mut term = self.term.lock();
        let start = Point::new(term.grid().topmost_line(), Column(0));
        let end = Point::new(term.grid().bottommost_line(), term.grid().last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        term.selection = Some(selection);
    }

    pub fn clear_selection(&self) {
        self.term.lock().selection = None;
    }

    /// The selected text, if anything non-empty is selected.
    pub fn selection_text(&self) -> Option<String> {
        self.term
            .lock()
            .selection_to_string()
            .filter(|s| !s.is_empty())
    }

    /// Its text, to be read on another thread.
    pub fn output(&self) -> Output {
        Output(self.term.clone())
    }

    pub fn has_selection(&self) -> bool {
        self.term
            .lock()
            .selection
            .as_ref()
            .is_some_and(|s| !s.is_empty())
    }

    /// The visible rows, styled with `palette`, ready to draw.
    pub fn screen(&self) -> Screen {
        let palette = *self
            .shared
            .palette
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let term = self.term.lock();
        Screen::build(&term, &palette)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Ends the reader thread, which closes the pseudo-terminal and with it the shell.
        // A pseudoterminal's thread ends when its sender (in `feeder`) is dropped.
        if let Some(sender) = self.shared.sender.get() {
            let _ = sender.send(Msg::Shutdown);
        }
    }
}

/// The emulator's settings: the same for programs and pseudoterminals. Programs may not
/// touch the clipboard (OSC 52).
fn config(scrollback: usize) -> Config {
    Config {
        scrolling_history: scrollback.min(MAX_SCROLLBACK),
        osc52: Osc52::Disabled,
        ..Config::default()
    }
}

/// The thread of a pseudoterminal: parses what is fed to it, in order, until it ends.
fn parse_fed(
    rx: Receiver<Fed>,
    term: &FairMutex<Term<Listener>>,
    shared: &Shared,
    forced: &Mutex<Option<Option<i32>>>,
) {
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
    let mut parser: Processor<StdSyncHandler> = Processor::new();
    // Ends when the terminal is dropped: nobody is left to tell.
    while let Ok(fed) = rx.recv() {
        match fed {
            Fed::Output(bytes) => {
                parser.advance(&mut *term.lock(), &bytes);
                shared.wake();
            }
            Fed::End(code) => return shared.update(|u| u.exited = Some(code)),
        }
        // Closed while the queue was full.
        if let Some(code) = *forced.lock().unwrap_or_else(|p| p.into_inner()) {
            return shared.update(|u| u.exited = Some(code));
        }
    }
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

/// Screen size for the emulator.
struct GridSize {
    cols: u16,
    rows: u16,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// A run of cells with one style, drawn as one piece of text.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub col: usize,
    /// Width in cells (wide characters take two).
    pub cells: usize,
    pub text: String,
    pub fg: Rgb,
    /// `None` for the default background (nothing to paint).
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
}

impl Run {
    fn same_style(&self, other: &Run) -> bool {
        self.fg == other.fg
            && self.bg == other.bg
            && self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strikeout == other.strikeout
    }

    /// Drops trailing spaces that would draw nothing (blank cells after the text).
    fn trim_invisible_end(&mut self) {
        if self.bg.is_some() || self.underline || self.strikeout {
            return;
        }
        if self.cells != self.text.chars().count() {
            return;
        }
        let kept = self.text.trim_end_matches(' ').len();
        self.cells -= self.text.len() - kept;
        self.text.truncate(kept);
    }

    /// Spaces on the default background draw nothing.
    fn is_invisible(&self) -> bool {
        self.bg.is_none()
            && !self.underline
            && !self.strikeout
            && self.text.chars().all(|c| c == ' ')
            || self.text.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    Block,
    HollowBlock,
    Underline,
    Beam,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub style: CursorStyle,
    /// The cursor is on a wide character (two cells).
    pub wide: bool,
    pub color: Rgb,
    /// The character under a block cursor, drawn in the background color.
    pub text: String,
}

/// What the visible part of the terminal looks like.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    /// One list of runs per visible row.
    pub lines: Vec<Vec<Run>>,
    pub cursor: Option<Cursor>,
    pub background: Rgb,
    /// Lines scrolled back from the bottom (0 when following the output).
    pub display_offset: usize,
    pub history: usize,
}

impl Screen {
    fn build(term: &Term<Listener>, palette: &Palette) -> Screen {
        let content = term.renderable_content();
        let grid = term.grid();
        let cols = grid.columns();
        let rows = grid.screen_lines();
        let offset = content.display_offset as i32;
        let overrides = content.colors;
        let selection = content.selection;
        let default_bg = palette.resolve(
            alacritty_terminal::vte::ansi::Color::Named(
                alacritty_terminal::vte::ansi::NamedColor::Background,
            ),
            overrides,
        );

        let mut lines: Vec<Vec<Run>> = vec![Vec::new(); rows];
        let mut cursor_text = String::new();
        let cursor_point = content.cursor.point;
        let mut cursor_wide = false;

        for indexed in content.display_iter {
            let cell = indexed.cell;
            let point = indexed.point;
            let row = (point.line.0 + offset) as usize;
            if row >= rows {
                continue;
            }
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let mut fg = palette.resolve(cell.fg, overrides);
            let mut bg = palette.resolve(cell.bg, overrides);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = color::dim(fg);
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let selected = selection.is_some_and(|s| s.contains(point));
            if selected {
                bg = palette.selection;
            }
            let mut text = String::with_capacity(4);
            text.push(if cell.c == '\t' { ' ' } else { cell.c });
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter().take(8));
            }
            if point == cursor_point {
                cursor_text = text.clone();
                cursor_wide = wide;
            }
            let run = Run {
                col: point.column.0,
                cells: if wide { 2 } else { 1 },
                text,
                fg,
                bg: (bg != default_bg || selected).then_some(bg),
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strikeout: cell.flags.contains(Flags::STRIKEOUT),
            };
            let line = &mut lines[row];
            match line.last_mut() {
                // Wide characters end a run so what follows starts on its own column.
                Some(last)
                    if last.same_style(&run)
                        && last.col + last.cells == run.col
                        && !wide
                        // A run holding a wide character (or combining marks) has
                        // fewer cells than characters: keep it separate.
                        && last.cells == last.text.chars().count() =>
                {
                    last.cells += 1;
                    last.text.push_str(&run.text);
                }
                _ => line.push(run),
            }
        }
        for line in &mut lines {
            for run in line.iter_mut() {
                run.trim_invisible_end();
            }
            line.retain(|run| !run.is_invisible());
        }

        let cursor_row = cursor_point.line.0 + offset;
        let cursor = match content.cursor.shape {
            CursorShape::Hidden => None,
            _ if !(0..rows as i32).contains(&cursor_row) => None,
            shape => Some(Cursor {
                row: cursor_row as usize,
                col: cursor_point.column.0,
                style: match shape {
                    CursorShape::Beam => CursorStyle::Beam,
                    CursorShape::Underline => CursorStyle::Underline,
                    CursorShape::HollowBlock => CursorStyle::HollowBlock,
                    _ => CursorStyle::Block,
                },
                wide: cursor_wide,
                color: palette.cursor,
                text: cursor_text,
            }),
        };

        Screen {
            cols,
            rows,
            lines,
            cursor,
            background: default_bg,
            display_offset: content.display_offset,
            history: grid.history_size(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    /// A terminal state fed directly, without a shell.
    fn term_with(output: &[u8], cols: u16, rows: u16) -> Term<Listener> {
        let size = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: 8,
            cell_height: 16,
        };
        let shared = Arc::new(Shared::new(Box::new(|| {}), size, false));
        let mut term = Term::new(
            Config::default(),
            &GridSize { cols, rows },
            Listener(shared),
        );
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        parser.advance(&mut term, output);
        term
    }

    #[test]
    fn plain_text_becomes_one_run_per_style() {
        let palette = Palette::default();
        let term = term_with(b"hello \x1b[31mred\x1b[0m!", 20, 3);
        let screen = Screen::build(&term, &palette);
        assert_eq!(screen.rows, 3);
        let texts: Vec<&str> = screen.lines[0].iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["hello", "red", "!"]);
        assert_eq!(screen.lines[0][1].fg, palette.ansi[1]);
        assert_eq!(screen.lines[0][1].col, 6);
        // Blank rows draw nothing.
        assert!(screen.lines[1].is_empty());
        let cursor = screen.cursor.unwrap();
        assert_eq!((cursor.row, cursor.col), (0, 10));
    }

    #[test]
    fn wide_characters_take_two_cells_and_end_runs() {
        let term = term_with("a漢b".as_bytes(), 10, 1);
        let screen = Screen::build(&term, &Palette::default());
        let runs: Vec<(usize, usize, &str)> = screen.lines[0]
            .iter()
            .map(|r| (r.col, r.cells, r.text.as_str()))
            .collect();
        assert_eq!(runs, [(0, 1, "a"), (1, 2, "漢"), (3, 1, "b")]);
    }

    #[test]
    fn inverse_and_backgrounds() {
        let palette = Palette::default();
        let term = term_with(b"\x1b[7mX\x1b[0m\x1b[42mY", 10, 1);
        let screen = Screen::build(&term, &palette);
        let x = &screen.lines[0][0];
        assert_eq!(x.fg, palette.background);
        assert_eq!(x.bg, Some(palette.foreground));
        assert_eq!(screen.lines[0][1].bg, Some(palette.ansi[2]));
    }

    #[test]
    fn hidden_cursor_is_not_drawn() {
        let term = term_with(b"\x1b[?25l", 10, 2);
        assert_eq!(Screen::build(&term, &Palette::default()).cursor, None);
    }

    #[test]
    fn output_joins_wrapped_rows_and_keeps_what_scrolled_away() {
        let term = term_with(b"first\r\nabcdefghijklm\r\n\xe4\xbd\xa0b\r\nlast  ", 10, 2);
        let lines = text_lines(&term, 100);
        assert_eq!(lines, ["first", "abcdefghijklm", "\u{4f60}b", "last"]);
        assert_eq!(text_lines(&term, 2), ["\u{4f60}b", "last"]);
    }

    /// Waits (at most 20 s) until the program's exit is reported.
    fn wait_for_exit(terminal: &Terminal) -> Option<i32> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Some(code) = terminal.take_updates().exited {
                return code;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the program never ended; its screen: {:?}",
                terminal.screen().lines
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn start(program: PathBuf, args: &[&str]) -> Terminal {
        Terminal::spawn(
            Options {
                shell: Shell {
                    name: "test".into(),
                    program,
                    args: args.iter().map(|a| a.to_string()).collect(),
                },
                cwd: None,
                scrollback: DEFAULT_SCROLLBACK,
                cols: 60,
                rows: 5,
                cell_width: 8,
                cell_height: 16,
                env: Vec::new(),
            },
            || {},
        )
        .unwrap()
    }

    #[test]
    fn the_exit_comes_after_the_last_output() {
        #[cfg(windows)]
        let mut terminal = start(
            procs::find_program("cmd").expect("cmd.exe"),
            &[
                "/d",
                "/c",
                "ping -n 2 127.0.0.1 >nul & echo one& ver& echo last-words& exit /b 3",
            ],
        );
        #[cfg(unix)]
        let mut terminal = start(
            "/bin/sh".into(),
            &["-c", "echo one; echo two; echo last-words; exit 3"],
        );
        // As the view does once it is laid out; the console host then sends its output
        // later than it would otherwise.
        terminal.resize(80, 10, 9, 20);
        assert_eq!(wait_for_exit(&terminal), Some(3));
        let screen = terminal.screen();
        assert!(
            screen
                .lines
                .iter()
                .any(|line| line.iter().any(|run| run.text.contains("last-words")))
        );
    }

    /// Much more than the reader takes at once is still on its way when the program ends.
    #[test]
    fn a_lot_of_output_right_before_the_exit_arrives() {
        prints_everything(20_000);
    }

    /// More than every buffer on the way holds: the program can only go on, and end, if
    /// the reader never stops while something is left to read.
    #[test]
    fn output_larger_than_every_buffer_never_stalls() {
        prints_everything(150_000);
    }

    fn prints_everything(lines: usize) {
        let file = std::env::temp_dir().join(format!("knurl-burst-{lines}-{}", std::process::id()));
        let text: String = (0..lines).map(|i| format!("line {i}\r\n")).collect();
        std::fs::write(&file, text + "last-words\r\n").unwrap();
        let path = file.to_string_lossy().into_owned();
        #[cfg(windows)]
        let terminal = start(
            procs::find_program("cmd").expect("cmd.exe"),
            &["/d", "/c", "type", &path],
        );
        #[cfg(unix)]
        let terminal = start("/bin/cat".into(), &[&path]);
        assert_eq!(wait_for_exit(&terminal), Some(0));
        std::fs::remove_file(&file).ok();
        let screen = terminal.screen();
        let shown = |text: &str| {
            let mut runs = screen.lines.iter().flatten();
            runs.any(|run| run.text.contains(text))
        };
        assert!(shown("last-words") && shown(&format!("line {}", lines - 1)));
    }

    #[test]
    fn a_stopped_program_reports_its_exit() {
        #[cfg(windows)]
        let terminal = start(
            procs::find_program("ping").expect("ping.exe"),
            &["-n", "60", "127.0.0.1"],
        );
        #[cfg(unix)]
        let terminal = start("/bin/sleep".into(), &["60"]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        // A program's terminal shows only what the program writes.
        assert_eq!(terminal.feed(b"x".to_vec()), Err(FeedError::Closed));
        assert!(!terminal.is_pseudo());
        terminal.stop();
        assert_ne!(wait_for_exit(&terminal), Some(0));
    }

    fn pseudo(cols: u16, rows: u16) -> Terminal {
        let options = PseudoOptions {
            name: "Mine".into(),
            scrollback: DEFAULT_SCROLLBACK,
            cols,
            rows,
            cell_width: 8,
            cell_height: 16,
        };
        Terminal::pseudo(options, || {}).unwrap()
    }

    /// Everything reported until `done` says so (at most 10 s).
    fn updates_until(terminal: &Terminal, done: impl Fn(&Updates) -> bool) -> Updates {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut all = Updates::default();
        loop {
            let new = terminal.take_updates();
            all.title = new.title.or(all.title.take());
            all.bell |= new.bell;
            all.exited = new.exited.or(all.exited);
            all.input.extend(new.input);
            all.resized = new.resized.or(all.resized);
            if done(&all) {
                return all;
            }
            assert!(std::time::Instant::now() < deadline, "never came: {all:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn shows(terminal: &Terminal, text: &str) -> bool {
        let screen = terminal.screen();
        let mut runs = screen.lines.iter().flatten();
        runs.any(|run| run.text.contains(text))
    }

    #[test]
    fn a_pseudoterminal_shows_what_is_written_and_ends_after_it() {
        let terminal = pseudo(40, 5);
        assert!(terminal.is_pseudo() && terminal.pid().is_none() && terminal.meter().is_none());
        assert_eq!(terminal.shell.name, "Mine");
        terminal.feed(b"\x1b[32mgreen\x1b[0m\r\n".to_vec()).unwrap();
        for i in 0..20 {
            terminal.feed(format!("line {i}\r\n").into_bytes()).unwrap();
        }
        terminal.feed(b"last words".to_vec()).unwrap();
        terminal.close(Some(3));
        // Only the first end counts, and nothing is taken after it.
        terminal.close(Some(0));
        assert_eq!(terminal.feed(b"late".to_vec()), Err(FeedError::Closed));
        let updates = updates_until(&terminal, |u| u.exited.is_some());
        assert_eq!(updates.exited, Some(Some(3)));
        assert!(shows(&terminal, "last words") && shows(&terminal, "line 19"));
        assert!(!shows(&terminal, "late"));
    }

    #[test]
    fn a_pseudoterminal_refuses_too_much_at_once() {
        let terminal = pseudo(40, 5);
        let big = vec![b'a'; MAX_FEED + 1];
        assert_eq!(terminal.feed(big), Err(FeedError::TooLarge));
        terminal.feed(vec![b'a'; MAX_FEED]).unwrap();
    }

    #[test]
    fn what_is_typed_into_a_pseudoterminal_comes_back_in_order() {
        let terminal = pseudo(40, 5);
        terminal.write(b"ab".to_vec());
        // The emulator answers a question about the cursor: that goes to the writer too.
        terminal.feed(b"xy\x1b[6n".to_vec()).unwrap();
        let updates = updates_until(&terminal, |u| u.input.ends_with(b"R"));
        assert_eq!(updates.input, b"ab\x1b[1;3R");
        // A paste larger than what may wait is dropped whole, not cut.
        terminal.write(vec![b'p'; MAX_PENDING_INPUT + 1]);
        terminal.write(b"z".to_vec());
        assert_eq!(terminal.take_updates().input, b"z");
    }

    #[test]
    fn a_pseudoterminal_is_as_guarded_as_a_program() {
        let terminal = pseudo(40, 5);
        // A clipboard write, a title with control characters, and a link: none reaches
        // the clipboard or the input, the title is cleaned.
        let evil =
            b"\x1b]52;c;ZXZpbA==\x07\x1b]0;Knurl\x1b[31m\x07\x1b]8;;command:x\x07link\x1b]8;;\x07";
        terminal.feed(evil.to_vec()).unwrap();
        terminal.feed(b"\x1b]52;c;?\x07done".to_vec()).unwrap();
        terminal.close(None);
        let updates = updates_until(&terminal, |u| u.exited.is_some());
        assert!(updates.input.is_empty(), "{updates:?}");
        let title = updates.title.flatten().unwrap_or_default();
        assert!(!title.chars().any(char::is_control), "{title:?}");
        assert!(shows(&terminal, "link") && shows(&terminal, "done"));
    }

    #[test]
    fn a_pseudoterminal_tells_its_size_and_may_have_it_fixed() {
        let mut terminal = pseudo(40, 5);
        terminal.resize(80, 24, 8, 16);
        assert_eq!(terminal.take_updates().resized, Some((80, 24)));
        // The same size again tells nothing.
        terminal.resize(80, 24, 8, 16);
        assert_eq!(terminal.take_updates().resized, None);
        terminal.fix_size(Some((5000, 0)));
        assert_eq!(terminal.size(), (MAX_FIXED_COLS, 1));
        assert_eq!(terminal.take_updates().resized, Some((MAX_FIXED_COLS, 1)));
        // The view's size changes nothing while it is fixed, and counts again after.
        terminal.resize(100, 30, 8, 16);
        assert_eq!(terminal.size(), (MAX_FIXED_COLS, 1));
        assert_eq!(terminal.wanted_size(), (100, 30));
        terminal.fix_size(None);
        assert_eq!(terminal.size(), (100, 30));
        // Stopping ends it without a code.
        terminal.stop();
        assert_eq!(
            updates_until(&terminal, |u| u.exited.is_some()).exited,
            Some(None)
        );
    }

    #[test]
    fn clearing_a_pseudoterminal_asks_its_writer_nothing() {
        let terminal = pseudo(40, 5);
        terminal.feed(b"old".to_vec()).unwrap();
        terminal.clear();
        terminal.feed(b"new".to_vec()).unwrap();
        terminal.close(None);
        let updates = updates_until(&terminal, |u| u.exited.is_some());
        assert!(updates.input.is_empty());
        assert!(shows(&terminal, "new") && !shows(&terminal, "old"));
    }

    #[test]
    fn titles_are_sanitized() {
        assert_eq!(sanitize_title("a\x07b\nc"), "abc");
        assert_eq!(sanitize_title(&"x".repeat(500)).len(), MAX_TITLE_CHARS);
    }
}
