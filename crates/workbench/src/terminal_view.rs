//! One integrated terminal: input, selection, scrolling and drawing.
//!
//! The shell's output is parsed on a background thread (`terminal` crate). This view is
//! woken when there is new output, takes a snapshot of the visible rows only when
//! something changed, and draws it as runs of styled text on a cell grid.

use std::ops::Range;
use std::rc::Rc;

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    App, Bounds, ClipboardItem, Context, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font, FontStyle, FontWeight,
    GlobalElementId, Hsla, InspectorElementId, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Position, PromptLevel, Rgba,
    ScrollEvent, ShapedLine, SharedString, Size, StrikethroughStyle, Style, Task, TextAlign,
    TextRun, UTF16Selection, UnderlineStyle, Window, div, fill, outline, point, prelude::*, px,
    relative, size,
};
use terminal::{FeedError, Mods, Palette, Rgb, Screen, SelectKind, Terminal};
use ui::theme;

use crate::actions::terminal::*;

/// Space around the cell grid, at 100% zoom.
const PADDING_X: f32 = 8.0;
const PADDING_Y: f32 = 4.0;
/// Most wheel notches turned into key presses or mouse reports at once.
const MAX_WHEEL_LINES: usize = 20;

pub enum TerminalEvent {
    /// The title shown in the panel changed.
    TitleChanged,
    /// The shell exited; the view stays until closed.
    Exited,
    /// Close this terminal (the user pressed a key after the shell exited).
    CloseRequested,
    /// A pseudoterminal: what was typed into it (and the emulator's answers), for its
    /// writer.
    Input(Vec<u8>),
    /// A pseudoterminal: its new size in cells, for its writer.
    Resized { cols: u16, rows: u16 },
}

/// Where the grid was drawn, for turning mouse positions into cells.
#[derive(Clone, Copy)]
struct Grid {
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    cols: usize,
    rows: usize,
}

pub struct TerminalView {
    terminal: Terminal,
    focus_handle: FocusHandle,
    screen: Option<Rc<Screen>>,
    /// The screen changed since the last snapshot.
    dirty: bool,
    palette: Palette,
    theme_generation: u64,
    /// Title set by the program, if any.
    title: Option<String>,
    exited: Option<Option<i32>>,
    /// Counts the times something was printed.
    printed: u64,
    /// Run Code's or a task's terminal: it keeps its name (the console title would be the helper's
    /// path), the helper itself says how the run ended, and it stays until the next run
    /// replaces it or it is closed.
    run_code: bool,
    /// What an extension calls it.
    name: Option<SharedString>,
    grid: Option<Grid>,
    has_selection: bool,
    selecting: bool,
    /// A mouse button press was reported to the program, so its release is too.
    reported_button: Option<terminal::MouseButton>,
    last_drag_cell: Option<(usize, usize)>,
    wheel_remainder: f32,
    /// Text being composed with an input method.
    marked: Option<String>,
    _wake: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The terminal colors of the active theme.
fn theme_palette() -> Palette {
    let theme = theme::active();
    let rgb = |key: &str| {
        let c = theme.color(key);
        Rgb {
            r: (c.r * 255.).round() as u8,
            g: (c.g * 255.).round() as u8,
            b: (c.b * 255.).round() as u8,
        }
    };
    const ANSI: [&str; 16] = [
        "terminal.ansiBlack",
        "terminal.ansiRed",
        "terminal.ansiGreen",
        "terminal.ansiYellow",
        "terminal.ansiBlue",
        "terminal.ansiMagenta",
        "terminal.ansiCyan",
        "terminal.ansiWhite",
        "terminal.ansiBrightBlack",
        "terminal.ansiBrightRed",
        "terminal.ansiBrightGreen",
        "terminal.ansiBrightYellow",
        "terminal.ansiBrightBlue",
        "terminal.ansiBrightMagenta",
        "terminal.ansiBrightCyan",
        "terminal.ansiBrightWhite",
    ];
    Palette {
        ansi: ANSI.map(rgb),
        foreground: rgb("terminal.foreground"),
        background: rgb("terminal.background"),
        cursor: rgb("terminalCursor.foreground"),
        selection: rgb("terminal.selectionBackground"),
    }
}

/// Shortens a title set by the program: a full path to an executable, which
/// Windows consoles report by default, becomes the program's name.
fn short_title(raw: &str) -> Option<String> {
    let title = raw.trim();
    if title.is_empty() {
        return None;
    }
    let lower = title.to_ascii_lowercase();
    if lower.ends_with(".exe") && (title.contains('\\') || title.contains('/')) {
        let name = title.rsplit(['\\', '/']).next().unwrap_or(title);
        let stem = &name[..name.len() - 4];
        if !stem.is_empty() {
            return Some(stem.to_string());
        }
    }
    Some(title.to_string())
}

fn hsla(c: Rgb) -> Hsla {
    Rgba {
        r: c.r as f32 / 255.,
        g: c.g as f32 / 255.,
        b: c.b as f32 / 255.,
        a: 1.,
    }
    .into()
}

fn mods(m: &gpui::Modifiers) -> Mods {
    Mods {
        shift: m.shift,
        alt: m.alt,
        ctrl: m.control,
    }
}

impl TerminalView {
    /// Wraps a started terminal. `wakes` receives a message whenever there is new output.
    pub fn new(
        terminal: Terminal,
        mut wakes: UnboundedReceiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let wake = cx.spawn(async move |this, cx| {
            while wakes.next().await.is_some() {
                if this.update(cx, |this, cx| this.on_wake(cx)).is_err() {
                    break;
                }
            }
        });
        let focus_handle = cx.focus_handle();
        // Programs that asked to know about focus (editors, tmux) are told.
        cx.on_focus(&focus_handle, window, |this, _, _| this.report_focus(true))
            .detach();
        cx.on_blur(&focus_handle, window, |this, _, _| this.report_focus(false))
            .detach();
        let palette = theme_palette();
        terminal.set_palette(palette);
        Self {
            terminal,
            focus_handle,
            screen: None,
            dirty: true,
            palette,
            theme_generation: theme::generation(),
            title: None,
            exited: None,
            printed: 0,
            run_code: false,
            name: None,
            grid: None,
            has_selection: false,
            selecting: false,
            reported_button: None,
            last_drag_cell: None,
            wheel_remainder: 0.,
            marked: None,
            _wake: wake,
        }
    }

    /// Makes this Run Code's or a task's terminal (see the `run_code` field).
    pub fn set_run_code(&mut self) {
        self.run_code = true;
    }

    /// Calls it by the name an extension gave it.
    pub fn set_name(&mut self, name: SharedString) {
        self.name = Some(name);
    }

    /// Calls it by a new name an extension gave it, and says so to its tab.
    pub fn rename(&mut self, name: SharedString, cx: &mut Context<Self>) {
        self.name = Some(name);
        cx.emit(TerminalEvent::TitleChanged);
        cx.notify();
    }

    pub fn pid(&self) -> Option<u32> {
        self.terminal.pid()
    }

    /// Types `text` for the user.
    pub fn send(&self, text: &str) {
        self.terminal.write(text.as_bytes().to_vec());
    }

    /// Whether it is a pseudoterminal: written to by an extension, running no program.
    pub fn is_pseudo(&self) -> bool {
        self.terminal.is_pseudo()
    }

    /// Shows output an extension wrote to its pseudoterminal.
    pub fn feed(&self, bytes: Vec<u8>) -> Result<(), FeedError> {
        if self.exited.is_some() {
            return Err(FeedError::Closed);
        }
        self.terminal.feed(bytes)
    }

    /// Ends a pseudoterminal once what was written is shown.
    pub fn close_pseudo(&self, code: Option<i32>) {
        self.terminal.close(code);
    }

    /// Fixes a pseudoterminal's size (`None`: the view's again).
    pub fn fix_size(&mut self, size: Option<(u16, u16)>, cx: &mut Context<Self>) {
        self.terminal.fix_size(size);
        self.dirty = true;
        cx.notify();
    }

    /// Ends the program and everything it started; its exit is reported as usual.
    pub fn stop(&self) {
        if self.exited.is_none() {
            self.terminal.stop();
        }
    }

    /// The name shown in the panel's tab.
    pub fn title(&self) -> String {
        let base = match &self.name {
            Some(name) => name.to_string(),
            None => self
                .title
                .as_deref()
                .filter(|_| !self.run_code)
                .and_then(short_title)
                .unwrap_or_else(|| self.terminal.shell.name.clone()),
        };
        match self.exited {
            Some(Some(code)) if code != 0 => format!("{base} (exit code {code})"),
            Some(_) => format!("{base} (exited)"),
            None => base,
        }
    }

    /// A meter for the shell and what it started, while it runs.
    pub fn meter(&self) -> Option<procs::Meter> {
        self.exited
            .is_none()
            .then(|| self.terminal.meter())
            .flatten()
    }

    /// The terminal's size in cells.
    pub fn grid_size(&self) -> (u16, u16) {
        self.terminal.size()
    }

    /// Changes whenever something was printed.
    pub fn printed(&self) -> u64 {
        self.printed
    }

    /// Its text, to be read on another thread.
    pub fn output(&self) -> terminal::Output {
        self.terminal.output()
    }

    pub fn exit_code(&self) -> Option<Option<i32>> {
        self.exited
    }

    fn on_wake(&mut self, cx: &mut Context<Self>) {
        let updates = self.terminal.take_updates();
        self.dirty = true;
        self.printed += 1;
        if let Some(title) = updates.title {
            self.title = title;
            cx.emit(TerminalEvent::TitleChanged);
        }
        // Before the exit, so its writer hears all that came before.
        if !updates.input.is_empty() && self.exited.is_none() {
            cx.emit(TerminalEvent::Input(updates.input));
        }
        if let Some((cols, rows)) = updates.resized {
            cx.emit(TerminalEvent::Resized { cols, rows });
        }
        if let Some(code) = updates.exited
            && self.exited.is_none()
        {
            self.exited = Some(code);
            cx.emit(TerminalEvent::Exited);
        }
        cx.notify();
    }

    fn report_focus(&mut self, focused: bool) {
        if self.exited.is_none() && self.terminal.modes().focus_reports {
            self.terminal
                .write(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec());
        }
    }

    /// Picks up a theme change: one generation check per frame, and the palette
    /// is rebuilt only when the theme really changed.
    fn sync_theme(&mut self) {
        let generation = theme::generation();
        if generation != self.theme_generation {
            self.theme_generation = generation;
            self.palette = theme_palette();
            self.terminal.set_palette(self.palette);
            self.dirty = true;
        }
    }

    /// The visible rows, rebuilt only when the output or the theme changed.
    fn screen(&mut self) -> Rc<Screen> {
        self.sync_theme();
        match &self.screen {
            Some(screen) if !self.dirty => screen.clone(),
            _ => {
                let screen = Rc::new(self.terminal.screen());
                self.screen = Some(screen.clone());
                self.dirty = false;
                screen
            }
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.has_selection = self.terminal.has_selection();
        cx.notify();
    }

    /// Sends typed input: follows the output again and drops the selection, as typing
    /// in a terminal does.
    fn send_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.exited.is_some() {
            return;
        }
        if self.has_selection {
            self.terminal.clear_selection();
        }
        self.terminal.scroll_to_bottom();
        self.terminal.write(bytes);
        self.changed(cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.exited.is_some() {
            // Keys go on to the window's shortcuts (Ctrl+Alt+N runs again).
            if self.run_code {
                return;
            }
            if !keystroke.is_modifier_key() {
                cx.stop_propagation();
                cx.emit(TerminalEvent::CloseRequested);
            }
            return;
        }
        // Cmd/Win combinations belong to the system and the editor, never the shell.
        if keystroke.modifiers.platform || keystroke.modifiers.function {
            return;
        }
        let app_cursor = self.terminal.modes().app_cursor;
        if let Some(bytes) = terminal::encode_key(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            mods(&keystroke.modifiers),
            app_cursor,
        ) {
            cx.stop_propagation();
            self.send_input(bytes, cx);
        }
    }

    // ---------------------------------------------------------------- mouse

    /// The cell under `position`, and whether it is the cell's right half.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize, bool)> {
        let grid = self.grid?;
        let x = f32::from(position.x - grid.origin.x) / f32::from(grid.cell.width);
        let y = f32::from(position.y - grid.origin.y) / f32::from(grid.cell.height);
        let col = (x.max(0.) as usize).min(grid.cols.saturating_sub(1));
        let row = (y.max(0.) as usize).min(grid.rows.saturating_sub(1));
        Some((row, col, x.fract() > 0.5))
    }

    /// Whether mouse events go to the program instead of selecting text. Holding Shift
    /// selects anyway, as in other terminals.
    fn reports_mouse(&self, modifiers: &gpui::Modifiers) -> bool {
        self.exited.is_none() && !modifiers.shift && self.terminal.modes().mouse
    }

    fn report(
        &mut self,
        button: terminal::MouseButton,
        action: terminal::MouseAction,
        cell: (usize, usize),
        modifiers: &gpui::Modifiers,
    ) {
        let sgr = self.terminal.modes().sgr_mouse;
        if let Some(bytes) =
            terminal::encode_mouse(button, action, cell.1, cell.0, mods(modifiers), sgr)
        {
            self.terminal.write(bytes);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let Some((row, col, right_half)) = self.cell_at(event.position) else {
            return;
        };
        let button = match event.button {
            MouseButton::Left => terminal::MouseButton::Left,
            MouseButton::Middle => terminal::MouseButton::Middle,
            MouseButton::Right => terminal::MouseButton::Right,
            _ => return,
        };
        if self.reports_mouse(&event.modifiers) {
            self.report(
                button,
                terminal::MouseAction::Press,
                (row, col),
                &event.modifiers,
            );
            self.reported_button = Some(button);
            self.last_drag_cell = Some((row, col));
            return;
        }
        match event.button {
            MouseButton::Left => {
                if event.modifiers.shift && self.has_selection {
                    self.terminal.select_update(row, col, right_half);
                } else {
                    let kind = match event.click_count {
                        0 | 1 => SelectKind::Simple,
                        2 => SelectKind::Word,
                        _ => SelectKind::Line,
                    };
                    self.terminal.select_start(row, col, right_half, kind);
                }
                self.selecting = true;
                self.changed(cx);
            }
            // Right click copies the selection, or pastes when there is none (as the
            // Windows console and VS Code on Windows do).
            MouseButton::Right => {
                if self.has_selection {
                    self.copy(&Copy, window, cx);
                } else {
                    self.paste(&Paste, window, cx);
                }
            }
            _ => {}
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button.is_none() {
            return;
        }
        let Some((row, col, right_half)) = self.cell_at(event.position) else {
            return;
        };
        if let Some(button) = self.reported_button {
            if self.terminal.modes().mouse_drag && self.last_drag_cell != Some((row, col)) {
                self.last_drag_cell = Some((row, col));
                self.report(
                    button,
                    terminal::MouseAction::Drag,
                    (row, col),
                    &event.modifiers,
                );
            }
            return;
        }
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            self.terminal.select_update(row, col, right_half);
            self.changed(cx);
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.reported_button.take() {
            if let Some((row, col, _)) = self.cell_at(event.position) {
                self.report(
                    button,
                    terminal::MouseAction::Release,
                    (row, col),
                    &event.modifiers,
                );
            }
            return;
        }
        if self.selecting {
            self.selecting = false;
            self.changed(cx);
        }
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let line_height = window.line_height();
        let delta = event.delta.pixel_delta(line_height);
        self.wheel_remainder += f32::from(delta.y) / f32::from(line_height);
        let lines = self.wheel_remainder.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.wheel_remainder -= lines as f32;
        cx.stop_propagation();
        let up = lines > 0;
        let count = (lines.unsigned_abs() as usize).min(MAX_WHEEL_LINES);
        let modes = self.terminal.modes();
        if self.reports_mouse(&event.modifiers) {
            if let Some((row, col, _)) = self.cell_at(event.position) {
                let button = if up {
                    terminal::MouseButton::WheelUp
                } else {
                    terminal::MouseButton::WheelDown
                };
                for _ in 0..count {
                    self.report(
                        button,
                        terminal::MouseAction::Press,
                        (row, col),
                        &event.modifiers,
                    );
                }
            }
        } else if modes.alt_screen && modes.alternate_scroll && self.exited.is_none() {
            // Full-screen programs (less, man, vim) scroll with arrow keys.
            let key = if up { "up" } else { "down" };
            if let Some(bytes) = terminal::encode_key(key, None, Mods::default(), modes.app_cursor)
            {
                self.terminal.write(bytes.repeat(count));
            }
        } else {
            self.terminal
                .scroll_lines(if up { count as i32 } else { -(count as i32) });
            self.changed(cx);
        }
    }

    // ---------------------------------------------------------------- actions

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.terminal.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        self.terminal.clear_selection();
        self.changed(cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            return;
        };
        if text.is_empty() || self.exited.is_some() {
            return;
        }
        let bracketed = self.terminal.modes().bracketed_paste;
        if !terminal::paste_runs_commands(&text, bracketed) {
            return self.send_input(terminal::encode_paste(&text, bracketed), cx);
        }
        // Without bracketed paste, each line would run as soon as it arrives.
        let lines = text.trim_end_matches(['\r', '\n']).lines().count();
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            &format!("Paste {lines} lines into the terminal?"),
            Some("The shell will run each line as a command as soon as it is pasted."),
            &["Paste", "Cancel"],
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| {
                    this.send_input(terminal::encode_paste(&text, false), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal.select_all();
        self.changed(cx);
    }

    fn clear(&mut self, _: &Clear, _: &mut Window, cx: &mut Context<Self>) {
        if self.exited.is_none() {
            self.terminal.clear();
        }
        self.changed(cx);
    }

    fn scroll_by(&mut self, lines: i32, cx: &mut Context<Self>) {
        self.terminal.scroll_lines(lines);
        self.changed(cx);
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.as_ref().map_or(0, |m| m.encode_utf16().count());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    /// Typed text (and text an input method commits) goes to the shell.
    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if !text.is_empty() {
            self.send_input(text.into_bytes(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _selected: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    /// Where the input method's candidate window goes: at the cursor.
    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let grid = self.grid?;
        let cursor = self.screen.as_ref()?.cursor.as_ref()?;
        Some(Bounds::new(
            point(
                grid.origin.x + grid.cell.width * cursor.col as f32,
                grid.origin.y + grid.cell.height * cursor.row as f32,
            ),
            grid.cell,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Before reading the palette, so the area around the grid changes with it.
        self.sync_theme();
        let background = hsla(self.palette.background);
        let (family, size) = ui::code_font::terminal(cx);
        // Run Code's helper already printed how the run ended.
        let exited = self.exited.filter(|_| !self.run_code);
        div()
            .id("terminal")
            .key_context(if self.has_selection {
                "Terminal text_selected"
            } else {
                "Terminal"
            })
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(|this, _: &ScrollUp, _, cx| this.scroll_by(1, cx)))
            .on_action(cx.listener(|this, _: &ScrollDown, _, cx| this.scroll_by(-1, cx)))
            .on_action(cx.listener(|this, _: &ScrollPageUp, _, cx| {
                this.terminal.scroll_page(true);
                this.changed(cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollPageDown, _, cx| {
                this.terminal.scroll_page(false);
                this.changed(cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollToTop, _, cx| {
                this.terminal.scroll_to_top();
                this.changed(cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollToBottom, _, cx| {
                this.terminal.scroll_to_bottom();
                this.changed(cx)
            }))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(background)
            .font_family(family)
            .text_size(theme::scaled(size))
            .cursor_text()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(TerminalElement { view: cx.entity() }),
            )
            .when_some(exited, |d, code| {
                let text = match code {
                    Some(code) => format!(
                        "The terminal process exited with code {code}. Press any key to close the terminal."
                    ),
                    None => "The terminal process ended. Press any key to close the terminal."
                        .to_string(),
                };
                d.child(
                    div()
                        .flex_none()
                        .px(theme::scaled(PADDING_X))
                        .py_1()
                        .font_family(theme::UI_FONT_FAMILY)
                        .text_size(theme::scaled(theme::UI_FONT_SIZE))
                        .text_color(theme::muted_foreground())
                        .child(text),
                )
            })
    }
}

/// Draws the cell grid of a [`TerminalView`].
struct TerminalElement {
    view: Entity<TerminalView>,
}

struct Prepaint {
    backgrounds: Vec<PaintQuad>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Vec<PaintQuad>,
    cursor_text: Option<(Point<Pixels>, ShapedLine)>,
}

impl gpui::Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            size: size(relative(1.).into(), relative(1.).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let scale = f32::from(window.rem_size()) / theme::BASE_REM;
        let text_style = window.text_style();
        let font = text_style.font();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let font_id = window.text_system().resolve_font(&font);
        let cell_width = window
            .text_system()
            .advance(font_id, font_size, 'm')
            .map(|s| s.width)
            .unwrap_or(font_size * 0.6);
        let cell = size(cell_width.max(px(1.)), line_height.max(px(1.)));
        let origin = bounds.origin + point(px(PADDING_X * scale), px(PADDING_Y * scale));
        let cols = (f32::from(bounds.size.width - px(PADDING_X * scale * 2.))
            / f32::from(cell.width))
        .floor()
        .max(2.) as usize;
        let rows = (f32::from(bounds.size.height - px(PADDING_Y * scale)) / f32::from(cell.height))
            .floor()
            .max(1.) as usize;

        let (screen, palette, focused, exited, marked) = self.view.update(cx, |view, _| {
            view.grid = Some(Grid {
                origin,
                cell,
                cols,
                rows,
            });
            let width = f32::from(cell.width).round() as u16;
            let height = f32::from(cell.height).round() as u16;
            // As asked last: a pseudoterminal's writer may have fixed another size.
            let (old_cols, old_rows) = view.terminal.wanted_size();
            if (old_cols as usize, old_rows as usize) != (cols, rows) {
                view.terminal.resize(
                    cols.min(u16::MAX as usize) as u16,
                    rows.min(u16::MAX as usize) as u16,
                    width,
                    height,
                );
                view.dirty = true;
            }
            (
                view.screen(),
                view.palette,
                view.focus_handle.is_focused(window),
                view.exited.is_some(),
                view.marked.clone(),
            )
        });

        let run_font = |bold: bool, italic: bool| Font {
            weight: if bold { FontWeight::BOLD } else { font.weight },
            style: if italic {
                FontStyle::Italic
            } else {
                font.style
            },
            ..font.clone()
        };
        let mut backgrounds = Vec::new();
        let mut lines = Vec::new();
        for (row, runs) in screen.lines.iter().enumerate().take(rows) {
            let y = origin.y + cell.height * row as f32;
            for run in runs {
                let x = origin.x + cell.width * run.col as f32;
                if let Some(bg) = run.bg {
                    backgrounds.push(fill(
                        Bounds::new(
                            point(x, y),
                            size(cell.width * run.cells as f32, cell.height),
                        ),
                        hsla(bg),
                    ));
                }
                if run.text.trim().is_empty() && !run.underline && !run.strikeout {
                    continue;
                }
                let color = hsla(run.fg);
                let text_run = TextRun {
                    len: run.text.len(),
                    font: run_font(run.bold, run.italic),
                    color,
                    background_color: None,
                    underline: run.underline.then_some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(color),
                        wavy: false,
                    }),
                    strikethrough: run.strikeout.then_some(StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(color),
                    }),
                };
                let shaped = window.text_system().shape_line(
                    run.text.clone().into(),
                    font_size,
                    &[text_run],
                    None,
                );
                lines.push((point(x, y), shaped));
            }
        }

        let mut cursor = Vec::new();
        let mut cursor_text = None;
        // A finished process takes no more input, so it shows no cursor.
        if let Some(c) = screen.cursor.as_ref().filter(|_| !exited) {
            let at = point(
                origin.x + cell.width * c.col as f32,
                origin.y + cell.height * c.row as f32,
            );
            let width = cell.width * if c.wide { 2. } else { 1. };
            let color = hsla(c.color);
            let thin = px((1.5 * scale).max(1.));
            if let Some(marked) = marked {
                // Text being composed with an input method, underlined at the cursor.
                let len = marked.len();
                let shaped = window.text_system().shape_line(
                    marked.into(),
                    font_size,
                    &[TextRun {
                        len,
                        font: font.clone(),
                        color: hsla(palette.foreground),
                        background_color: Some(hsla(palette.background)),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(hsla(palette.foreground)),
                            wavy: false,
                        }),
                        strikethrough: None,
                    }],
                    None,
                );
                cursor_text = Some((at, shaped));
            } else if !focused || c.style == terminal::CursorStyle::HollowBlock {
                cursor.push(outline(
                    Bounds::new(at, size(width, cell.height)),
                    color,
                    gpui::BorderStyle::Solid,
                ));
            } else {
                match c.style {
                    terminal::CursorStyle::Block | terminal::CursorStyle::HollowBlock => {
                        cursor.push(fill(Bounds::new(at, size(width, cell.height)), color));
                        if !c.text.trim().is_empty() {
                            let len = c.text.len();
                            let shaped = window.text_system().shape_line(
                                c.text.clone().into(),
                                font_size,
                                &[TextRun {
                                    len,
                                    font: font.clone(),
                                    color: hsla(palette.background),
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                }],
                                None,
                            );
                            cursor_text = Some((at, shaped));
                        }
                    }
                    terminal::CursorStyle::Beam => {
                        cursor.push(fill(Bounds::new(at, size(thin, cell.height)), color));
                    }
                    terminal::CursorStyle::Underline => {
                        let y = at.y + cell.height - thin;
                        cursor.push(fill(Bounds::new(point(at.x, y), size(width, thin)), color));
                    }
                }
            }
        }

        Prepaint {
            backgrounds,
            lines,
            cursor,
            cursor_text,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.view.read(cx).focus_handle.clone();
        // Routes typed text and input-method composition to the terminal.
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
        let line_height = window.line_height();
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in prepaint.backgrounds.drain(..) {
                window.paint_quad(quad);
            }
            for (origin, line) in &prepaint.lines {
                line.paint(*origin, line_height, TextAlign::Left, None, window, cx)
                    .ok();
            }
            for quad in prepaint.cursor.drain(..) {
                window.paint_quad(quad);
            }
            if let Some((origin, line)) = &prepaint.cursor_text {
                line.paint(*origin, line_height, TextAlign::Left, None, window, cx)
                    .ok();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::short_title;

    #[test]
    fn titles_with_executable_paths_show_the_program_name() {
        assert_eq!(
            short_title(r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe").as_deref(),
            Some("powershell")
        );
        assert_eq!(short_title("/usr/bin/tool.EXE").as_deref(), Some("tool"));
        assert_eq!(
            short_title("  vim notes.txt ").as_deref(),
            Some("vim notes.txt")
        );
        assert_eq!(short_title("setup.exe").as_deref(), Some("setup.exe"));
        assert_eq!(short_title(r"C:\dir\.exe").as_deref(), Some(r"C:\dir\.exe"));
        assert_eq!(short_title("   "), None);
    }
}
