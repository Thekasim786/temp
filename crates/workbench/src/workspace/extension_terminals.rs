//! Terminals of extensions. An extension reaches only the ones its own host opened, by a
//! number it was given.
//!
//! - **Program terminals** (a shell or a program) only for extensions with full access:
//!   what is typed there runs.
//! - **Pseudoterminals** (`createTerminal({ pty })`, ADR-046) for any extension: they start
//!   nothing, and show what the extension writes, parsed by the same emulator with the same
//!   refusals as a program's output. What the user types goes to the extension, which could
//!   already ask for any text. Its output is bounded: one piece at a time, each at most
//!   [`terminal::MAX_FEED`] bytes, at most [`RATE`] bytes a second; its tab names the
//!   extension, so that it can't pass for the user's shell.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use extensions::programs::one_line;
use gpui::{Context, Entity, SharedString, Subscription, WeakEntity, Window};
use serde_json::{Map, Value, json};
use terminal::Shell;

use super::Workspace;
use crate::language_servers::{HostReply, LanguageServers};
use crate::panel_tabs::PanelView;
use crate::terminal_view::{TerminalEvent, TerminalView};

/// Longest text typed at once.
const MAX_TEXT: usize = 1024 * 1024;
/// Output of one pseudoterminal: bytes a second, and how much may come at once.
const RATE: f64 = 2.0 * 1024.0 * 1024.0;
const BURST: f64 = 4.0 * 1024.0 * 1024.0;
/// Longest name of a terminal shown, in characters.
const MAX_NAME: usize = 60;

#[derive(Default)]
pub(super) struct ExtensionTerminals {
    last: u64,
    open: HashMap<u64, Opened>,
}

struct Opened {
    /// The host that opened it: the only one that reaches it.
    host: u64,
    view: WeakEntity<TerminalView>,
    pseudo: Option<Pseudo>,
}

/// What a terminal of an extension is.
pub(super) enum Kept {
    /// One that runs a program or a shell.
    Program,
    /// A pseudoterminal, with the name of its extension.
    Pseudo(SharedString),
    /// The pseudoterminal of a task its extension runs itself: named after the task.
    Task,
}

/// What a pseudoterminal needs beside its view.
struct Pseudo {
    /// The extension's name, which its tab always shows; `None` for a task's, which
    /// keeps the task's name.
    extension: Option<SharedString>,
    meter: Meter,
    /// The host was told that it ended.
    told: bool,
    _events: Subscription,
}

pub(super) struct Wanted {
    pub name: SharedString,
    /// The user's own shell without one.
    pub program: Option<String>,
    pub arguments: Vec<String>,
    pub folder: Option<PathBuf>,
    pub env: Map<String, Value>,
}

/// How fast a pseudoterminal's writer may go: a bucket of bytes that fills at [`RATE`]
/// up to [`BURST`]. The writer waits for each piece to be taken before it sends the next;
/// the answer comes once the bucket allows it.
#[derive(Clone, Copy, Debug)]
struct Meter {
    bytes: f64,
    at: Instant,
}

impl Meter {
    fn new(now: Instant) -> Self {
        Self {
            bytes: BURST,
            at: now,
        }
    }

    /// Takes `size` bytes at `now`: how long the writer is to wait before the next piece,
    /// or `None` if it did not wait for the last one.
    fn take(&mut self, size: usize, now: Instant) -> Option<Duration> {
        let filled = now.saturating_duration_since(self.at).as_secs_f64() * RATE;
        self.at = now;
        self.bytes = (self.bytes + filled).min(BURST);
        // A byte of slack for the clock's rounding.
        if self.bytes < -1.0 {
            return None;
        }
        self.bytes -= size as f64;
        Some(match self.bytes {
            left if left >= 0.0 => Duration::ZERO,
            owed => Duration::from_secs_f64(-owed / RATE),
        })
    }
}

/// The name a pseudoterminal's tab shows: the extension's first, so that no extension can
/// make one look like the user's shell or another program.
/// A pseudoterminal an extension asks for.
pub(super) struct PseudoAsked {
    /// The extension's name, which its tab starts with.
    pub extension: SharedString,
    /// The name it gives the terminal.
    pub name: String,
    /// Shown once open, taking the keyboard if `true`.
    pub show: Option<bool>,
}

fn pseudo_label(extension: &str, name: &str) -> SharedString {
    let extension = one_line(extension, MAX_NAME);
    let name = one_line(name, MAX_NAME);
    if name.is_empty() || name == extension {
        return extension.into();
    }
    format!("{extension}: {name}").into()
}

/// Text typed into a pseudoterminal, as its writer gets it: invalid UTF-8 (never from the
/// keyboard) is replaced, not dropped.
fn typed(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A size an extension fixes for its pseudoterminal; `None` gives it back to the view.
fn fixed_size(cols: Option<u32>, rows: Option<u32>) -> Option<(u16, u16)> {
    let clamp = |n: u32| n.min(u16::MAX as u32) as u16;
    Some((clamp(cols?), clamp(rows?)))
}

impl Workspace {
    pub(super) fn open_extension_terminal(
        &mut self,
        host: u64,
        wanted: Wanted,
        show: Option<bool>,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let program = match &wanted.program {
            None => None,
            Some(name) => match procs::find_program(name) {
                Some(program) => Some(Shell {
                    name: wanted.name.to_string(),
                    program,
                    args: wanted.arguments,
                }),
                None => return reply.refuse("the program for its terminal was not found"),
            },
        };
        let env = (wanted.env.into_iter())
            .filter_map(|(name, value)| Some((name, value.as_str()?.to_owned())))
            .collect();
        let folder = wanted.folder.or_else(|| self.root(cx));
        let panel = self.terminal_panel(window, cx);
        let opened = panel.update(cx, |panel, cx| {
            panel.open_for_extension(wanted.name, program, folder, env, window, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(view) = opened.await else {
                return reply.refuse("its terminal could not be started");
            };
            this.update_in(cx, |this, window, cx| {
                let id = this.keep_extension_terminal(host, &view, Kept::Program, cx);
                reply.answer(json!({ "id": id, "pid": view.read(cx).pid() }));
                if let Some(focus) = show {
                    this.show_extension_terminal(host, id, focus, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens a pseudoterminal for an extension: it starts no program and shows only
    /// what the extension writes.
    pub(super) fn open_pseudo_terminal(
        &mut self,
        host: u64,
        asked: PseudoAsked,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PseudoAsked {
            extension,
            name,
            show,
        } = asked;
        let label = pseudo_label(&extension, &name);
        let panel = self.terminal_panel(window, cx);
        let opened = panel.update(cx, |panel, cx| panel.open_pseudo(label, window, cx));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(view) = opened.await else {
                return reply.refuse("its terminal could not be opened");
            };
            this.update_in(cx, |this, window, cx| {
                let id = this.keep_extension_terminal(host, &view, Kept::Pseudo(extension), cx);
                let (cols, rows) = view.read(cx).grid_size();
                reply.answer(json!({ "id": id, "cols": cols, "rows": rows }));
                if let Some(focus) = show {
                    this.show_extension_terminal(host, id, focus, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Gives a terminal of host `host` its number; a pseudoterminal is followed for what
    /// its writer hears.
    pub(super) fn keep_extension_terminal(
        &mut self,
        host: u64,
        view: &Entity<TerminalView>,
        kept: Kept,
        cx: &mut Context<Self>,
    ) -> u64 {
        let terminals = &mut self.extension_terminals;
        terminals.last += 1;
        let id = terminals.last;
        let extension = match kept {
            Kept::Program => None,
            Kept::Pseudo(extension) => Some(Some(extension)),
            Kept::Task => Some(None),
        };
        let pseudo = extension.map(|extension| Pseudo {
            extension,
            meter: Meter::new(Instant::now()),
            told: false,
            _events: cx.subscribe(view, move |this, view, event, cx| {
                this.pseudo_event(id, &view, event, cx)
            }),
        });
        let opened = Opened {
            host,
            view: view.downgrade(),
            pseudo,
        };
        self.extension_terminals.open.insert(id, opened);
        cx.observe_release(view, move |this, view, cx| {
            let told = match this.extension_terminals.open.remove(&id) {
                Some(Opened {
                    pseudo: Some(pseudo),
                    ..
                }) => pseudo.told,
                Some(_) => false,
                None => return,
            };
            if !told {
                tell_closed(host, id, view.exit_code().flatten(), cx);
            }
        })
        .detach();
        id
    }

    /// What a pseudoterminal's writer hears: what was typed, its size, and its end.
    fn pseudo_event(
        &mut self,
        id: u64,
        view: &Entity<TerminalView>,
        event: &TerminalEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(opened) = self.extension_terminals.open.get_mut(&id) else {
            return;
        };
        let host = opened.host;
        match event {
            TerminalEvent::Input(bytes) => {
                let typed = json!({ "id": id, "data": typed(bytes) });
                tell_host(host, "knurl/terminalInput", typed, cx);
            }
            TerminalEvent::Resized { cols, rows } => {
                let size = json!({ "id": id, "cols": cols, "rows": rows });
                tell_host(host, "knurl/terminalResized", size, cx);
            }
            // Told at once, not when the tab closes: it may stay to show its exit code.
            TerminalEvent::Exited => {
                if let Some(pseudo) = opened.pseudo.as_mut().filter(|p| !p.told) {
                    pseudo.told = true;
                    tell_closed(host, id, view.read(cx).exit_code().flatten(), cx);
                }
            }
            TerminalEvent::TitleChanged | TerminalEvent::CloseRequested => {}
        }
    }

    /// Terminal `id`, if host `host` opened it.
    fn extension_terminal(&self, host: u64, id: u64) -> Option<Entity<TerminalView>> {
        let opened = self.extension_terminals.open.get(&id)?;
        (opened.host == host).then(|| opened.view.upgrade())?
    }

    pub(super) fn type_in_extension_terminal(
        &self,
        host: u64,
        id: u64,
        text: &str,
        cx: &Context<Self>,
    ) {
        // A pseudoterminal's own extension hears what is typed there: the host gives it.
        if let Some(view) = self
            .extension_terminal(host, id)
            .filter(|view| text.len() <= MAX_TEXT && !view.read(cx).is_pseudo())
        {
            view.read(cx).send(text);
        }
    }

    pub(super) fn show_extension_terminal(
        &mut self,
        host: u64,
        id: u64,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.extension_terminal(host, id) else {
            return;
        };
        self.panel_visible = true;
        self.panel_view = PanelView::Terminal;
        let panel = self.terminal_panel(window, cx);
        panel.update(cx, |panel, cx| panel.show(&view, focus, window, cx));
        cx.notify();
    }

    pub(super) fn close_extension_terminal(
        &mut self,
        host: u64,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.extension_terminal(host, id) {
            let panel = self.terminal_panel(window, cx);
            panel.update(cx, |panel, cx| panel.kill(view.entity_id(), window, cx));
        }
    }

    /// The pseudoterminal `id` of host `host`, with what else is kept of it.
    fn pseudo_terminal(
        &mut self,
        host: u64,
        id: u64,
    ) -> Option<(Entity<TerminalView>, &mut Pseudo)> {
        let opened = self.extension_terminals.open.get_mut(&id)?;
        if opened.host != host {
            return None;
        }
        let view = opened.view.upgrade()?;
        Some((view, opened.pseudo.as_mut()?))
    }

    /// An extension writes to its pseudoterminal. The answer comes when it may write again.
    pub(super) fn write_pseudo_terminal(
        &mut self,
        host: u64,
        id: u64,
        data: String,
        reply: Rc<HostReply>,
        cx: &mut Context<Self>,
    ) {
        let Some((view, pseudo)) = self.pseudo_terminal(host, id) else {
            return reply.refuse("there is no such terminal");
        };
        if data.len() > terminal::MAX_FEED {
            return reply.refuse("it wrote too much at once");
        }
        let Some(wait) = pseudo.meter.take(data.len(), Instant::now()) else {
            return reply.refuse("it wrote again before its last output was shown");
        };
        if let Err(why) = view.read(cx).feed(data.into_bytes()) {
            return reply.refuse(&why.to_string());
        }
        if wait.is_zero() {
            return reply.answer(json!(true));
        }
        let timer = cx.background_executor().timer(wait);
        cx.spawn(async move |_, _| {
            timer.await;
            reply.answer(json!(true));
        })
        .detach();
    }

    /// An extension ends its pseudoterminal (`onDidClose`), once what it wrote is shown.
    pub(super) fn end_pseudo_terminal(
        &mut self,
        host: u64,
        id: u64,
        code: Option<i32>,
        cx: &mut Context<Self>,
    ) {
        if let Some((view, _)) = self.pseudo_terminal(host, id) {
            view.read(cx).close_pseudo(code);
        }
    }

    /// An extension renames its pseudoterminal (`onDidChangeName`).
    pub(super) fn rename_pseudo_terminal(
        &mut self,
        host: u64,
        id: u64,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        // A task's keeps the task's name.
        if let Some((view, Some(extension))) =
            (self.pseudo_terminal(host, id)).map(|(view, pseudo)| (view, pseudo.extension.clone()))
        {
            let label = pseudo_label(&extension, name);
            view.update(cx, |view, cx| view.rename(label, cx));
        }
    }

    /// An extension fixes the size of its pseudoterminal (`onDidOverrideDimensions`).
    pub(super) fn size_pseudo_terminal(
        &mut self,
        host: u64,
        id: u64,
        cols: Option<u32>,
        rows: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if let Some((view, _)) = self.pseudo_terminal(host, id) {
            view.update(cx, |view, cx| view.fix_size(fixed_size(cols, rows), cx));
        }
    }

    /// Host `host` ended: nobody writes to its pseudoterminals any more.
    pub(super) fn end_pseudo_terminals_of(&mut self, host: u64, cx: &mut Context<Self>) {
        for opened in self.extension_terminals.open.values_mut() {
            let Some(pseudo) = opened.pseudo.as_mut().filter(|_| opened.host == host) else {
                continue;
            };
            // Nobody is left to tell.
            pseudo.told = true;
            if let Some(view) = opened.view.upgrade() {
                view.read(cx).close_pseudo(None);
            }
        }
    }
}

fn tell_host(host: u64, method: &str, params: Value, cx: &gpui::App) {
    let client = LanguageServers::global(cx).and_then(|s| s.read(cx).host_client(host));
    if let Some(client) = client {
        let _ = client.notify_raw(method, params);
    }
}

/// Tells a host that a terminal of its own is gone, with its exit code if it has one.
fn tell_closed(host: u64, id: u64, code: Option<i32>, cx: &gpui::App) {
    tell_host(
        host,
        "knurl/terminalClosed",
        json!({ "id": id, "code": code }),
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_writer_that_waits_goes_at_the_rate_and_one_that_does_not_is_refused() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        // What fits in the bucket is taken at once.
        assert_eq!(meter.take(64 * 1024, start), Some(Duration::ZERO));
        let mut now = start;
        let mut waited = Duration::ZERO;
        // 20 MiB more in pieces of 64 KiB, each sent when the last answer came.
        for _ in 0..320 {
            let wait = meter.take(64 * 1024, now).expect("it waited");
            now += wait;
            waited += wait;
        }
        // The first 4 MiB come at once, the rest at 2 MiB a second.
        let expected = (20.0 * 1024.0 * 1024.0 + 64.0 * 1024.0 - BURST) / RATE;
        assert!(
            (waited.as_secs_f64() - expected).abs() < 0.01,
            "{waited:?} for {expected}"
        );
        // Without waiting for its answer, the next piece is refused.
        let wait = meter.take(64 * 1024, now).unwrap();
        assert!(!wait.is_zero());
        assert_eq!(meter.take(1, now), None);
        // After a pause the bucket is full again, but never fuller.
        let later = now + Duration::from_secs(60);
        assert_eq!(meter.take(BURST as usize, later), Some(Duration::ZERO));
        assert!(meter.take(1, later).unwrap() > Duration::ZERO);
    }

    #[test]
    fn a_pseudoterminal_always_names_its_extension() {
        assert_eq!(pseudo_label("Sample", "Build"), "Sample: Build");
        assert_eq!(pseudo_label("Sample", ""), "Sample");
        assert_eq!(pseudo_label("Sample", "Sample"), "Sample");
        // Not on a line of its own, not hidden, not too long.
        assert_eq!(pseudo_label("Sample", "pwsh\n\u{202e}x"), "Sample: pwsh x");
        let long = pseudo_label("Sample", &"x".repeat(500));
        assert!(long.starts_with("Sample: ") && long.chars().count() == 8 + MAX_NAME);
    }

    #[test]
    fn what_is_typed_and_sizes_are_read_safely() {
        assert_eq!(typed("é\x1b[A".as_bytes()), "é\x1b[A");
        assert_eq!(typed(&[b'a', 0xff, b'b']), "a\u{fffd}b");
        assert_eq!(fixed_size(Some(80), Some(24)), Some((80, 24)));
        assert_eq!(fixed_size(Some(80), None), None);
        assert_eq!(fixed_size(Some(u32::MAX), Some(1)), Some((u16::MAX, 1)));
    }
}
