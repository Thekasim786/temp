//! A web page of an extension, in a tab or in the side bar (ADR-041).
//!
//! The page itself is a window of the system's web view, which the system draws above ours.
//! This keeps it where it belongs: [`PageView::settle`] runs after each frame, puts it where
//! it was drawn, and takes it away when it was not. A page out of sight is ended after a
//! moment and made again when it is shown, with the state it stored, unless its extension
//! asked for it to go on.
//!
//! The web view calls Windows, and Windows may call our window back at once. So nothing of it
//! is touched while GPUI is at work: a task of its own ([`drive`]) does what is asked here.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use extensions::Access;
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{
    App, Bounds, Context, EventEmitter, FocusHandle, Focusable, Keystroke, Modifiers, Pixels,
    SharedString, Subscription, Task, Window, canvas, div, prelude::*,
};
use keymap::{Keymap, Stroke};
use pages::{Area, Content, Event, Key, Look, Options, Owner, Page, Place, Site, limits};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use ui::theme::{self, Theme, scaled};

use crate::language_servers::PageKey;

/// How long a page out of sight is kept, for the user who looks away for a moment.
const LINGER: Duration = Duration::from_secs(2);

pub(crate) enum WebPageEvent {
    /// `by_user`: just after a click or a key press in it.
    Said { json: String, by_user: bool },
    /// A link was clicked that leads out of it.
    Link(String),
    /// The keyboard is its now: menus that are open have lost it.
    Entered,
    /// What the user sees of it changed.
    Seen { visible: bool, active: bool },
    /// In the editor of a file: the user saves, undoes or redoes, which the editor does
    /// with the file.
    File(FileDo),
}

/// What the user does with the file a page is the editor of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileDo {
    Save,
    Undo,
    Redo,
}

impl EventEmitter<WebPageEvent> for PageView {}

/// What a page is, from the start.
pub(crate) struct About {
    pub key: PageKey,
    /// The extension's id and name.
    pub extension: SharedString,
    pub from: SharedString,
    pub access: Access,
    pub title: SharedString,
    /// The extension's name for this kind of page (tabs only).
    pub view_type: Option<SharedString>,
    /// Of the side bar, not a tab.
    pub in_view: bool,
    /// The editor of a file, by its name: saving, undoing and redoing in it are the
    /// editor's.
    pub custom: Option<SharedString>,
    pub retain: bool,
    /// The folders whose files it may show at most.
    pub within: Vec<PathBuf>,
}

/// What [`drive`] is to do with the page.
enum Do {
    Make(Box<Options>),
    Load(Content),
    Post(String),
    Dress(Look),
    Place(Option<Place>),
    /// Whether it should have the keyboard.
    Keyboard(bool),
    End,
}

/// What the task and the web view's callbacks share with the view.
#[derive(Default)]
struct Shared {
    page: RefCell<Option<Page>>,
    /// The key presses the editor takes.
    taken: RefCell<HashSet<Stroke>>,
    /// The page took the keyboard, and the view has not heard of it yet.
    entering: Cell<bool>,
}

/// Where a page is, and the part of that to be seen.
type Painted = (Bounds<Pixels>, Bounds<Pixels>);

pub(crate) struct PageView {
    pub about: About,
    /// Its links may run commands.
    pub commands: bool,
    content: Option<Content>,
    /// What it stored with `setState`.
    state: Option<String>,
    /// Messages that came before there was a page.
    early: VecDeque<String>,
    problem: Option<SharedString>,
    focus_handle: FocusHandle,
    orders: UnboundedSender<Do>,
    shared: Rc<Shared>,
    made: bool,
    was_made: bool,
    /// Where it was in the last frame: its own bounds, and what of them was in sight.
    painted: Rc<Cell<Option<Painted>>>,
    place: Option<Place>,
    seen: (bool, bool),
    /// When it went out of sight; `None` if it never was in sight.
    hidden_since: Option<Instant>,
    dressed: Option<Arc<Theme>>,
    keymap: Option<Arc<Keymap>>,
    lingering: Option<Task<()>>,
    _hearing: Task<()>,
    _subscriptions: [Subscription; 2],
}

/// Does what is asked, one after the other, while nothing of GPUI is in use.
async fn drive(
    mut orders: UnboundedReceiver<Do>,
    shared: Rc<Shared>,
    heard: UnboundedSender<Event>,
) {
    while let Some(order) = orders.next().await {
        let order = match order {
            Do::Make(options) => {
                let owner = Owner {
                    event: {
                        let shared = shared.clone();
                        let heard = heard.clone();
                        Rc::new(move |event| {
                            if event == Event::Focused {
                                shared.entering.set(true);
                            }
                            let _ = heard.unbounded_send(event);
                        })
                    },
                    takes: {
                        let shared = shared.clone();
                        Rc::new(move |key| takes(&shared.taken.borrow(), key))
                    },
                };
                match Page::new(*options, owner) {
                    Ok(page) => *shared.page.borrow_mut() = Some(page),
                    Err(missing) => {
                        let _ = heard.unbounded_send(Event::Failed(missing.words().into()));
                    }
                }
                continue;
            }
            // Taken out first: ending it may call back.
            Do::End => {
                let page = shared.page.borrow_mut().take();
                drop(page);
                continue;
            }
            other => other,
        };
        let page = shared.page.borrow();
        let Some(page) = page.as_ref() else {
            continue;
        };
        match order {
            Do::Load(content) => page.load(content),
            Do::Post(json) => page.post(json),
            Do::Dress(look) => page.dress(look),
            Do::Place(place) => page.place(place),
            Do::Keyboard(true) if !page.has_keyboard() => page.take_keyboard(),
            // The user has just clicked in it: the view will hear of that.
            Do::Keyboard(false) if page.has_keyboard() && !shared.entering.get() => {
                page.give_keyboard_back()
            }
            _ => {}
        }
    }
    let page = shared.page.borrow_mut().take();
    drop(page);
}

fn takes(taken: &HashSet<Stroke>, key: &Key) -> bool {
    if stays(key) {
        return false;
    }
    taken.contains(&Stroke {
        ctrl: key.control,
        shift: key.shift,
        alt: key.alt,
        meta: key.platform,
        key: key.key.clone(),
    })
}

/// Key presses that belong to the page whatever the shortcuts say: typing and editing.
fn stays(key: &Key) -> bool {
    let number = key.key.strip_prefix('f');
    let function = number.is_some_and(|number| number.parse::<u8>().is_ok());
    if function || key.alt || key.platform {
        return false;
    }
    if !key.control {
        return true;
    }
    const EDITING: [&str; 13] = [
        "a",
        "c",
        "v",
        "x",
        "y",
        "z",
        "left",
        "right",
        "home",
        "end",
        "backspace",
        "delete",
        "enter",
    ];
    // Ctrl+Shift+C and the like are shortcuts again.
    EDITING.contains(&key.key.as_str()) && !(key.shift && key.key.len() == 1 && key.key != "z")
}

/// The first key presses of every shortcut: those that begin a chord are taken too.
fn first_strokes(keymap: &Keymap) -> HashSet<Stroke> {
    let strokes = keymap.bindings.iter().filter_map(|b| b.keys.0.first());
    strokes.cloned().collect()
}

/// Whether `key` alone is a shortcut of Save, as the user has them.
fn is_save(keymap: &Keymap, key: &Key) -> bool {
    let Some(save) = keymap::command_index(SAVE) else {
        return false;
    };
    let stroke = Stroke {
        ctrl: key.control,
        shift: key.shift,
        alt: key.alt,
        meta: key.platform,
        key: key.key.clone(),
    };
    (keymap.bindings_for(save)).any(|binding| binding.keys.0 == [stroke.clone()])
}

/// VS Code's id of Save.
const SAVE: &str = "workbench.action.files.save";

impl PageView {
    /// Whether `key` is the user's shortcut of Save.
    fn saves(&self, key: &Key) -> bool {
        self.keymap
            .as_ref()
            .is_some_and(|keymap| is_save(keymap, key))
    }

    pub fn new(about: About, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (orders, to_do) = unbounded();
        let (heard, mut hearing) = unbounded();
        let shared = Rc::new(Shared::default());
        // Ends, and the page with it, once `orders` is gone.
        cx.spawn({
            let shared = shared.clone();
            async move |_, _| drive(to_do, shared, heard).await
        })
        .detach();
        let hearing = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = hearing.next().await {
                let done = this.update_in(cx, |this, window, cx| this.hear(event, window, cx));
                if done.is_err() {
                    return;
                }
            }
        });
        let subscriptions = [
            // Half of a chord, or the rest of it: the keyboard goes with it.
            cx.observe_pending_input(window, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |this, _, cx| {
                let shared = this.shared.clone();
                let hidden = shared
                    .page
                    .try_borrow()
                    .is_ok_and(|page| page.as_ref().is_some_and(|page| page.is_window_hidden()));
                // Minimized: there are no frames to tell the page by.
                if hidden {
                    this.put(None);
                }
                cx.notify();
            }),
        ];
        Self {
            about,
            commands: false,
            content: None,
            state: None,
            early: VecDeque::new(),
            problem: None,
            focus_handle: cx.focus_handle(),
            orders,
            shared,
            made: false,
            was_made: false,
            painted: Rc::default(),
            place: None,
            seen: (true, false),
            hidden_since: None,
            dressed: None,
            keymap: None,
            lingering: None,
            _hearing: hearing,
            _subscriptions: subscriptions,
        }
    }

    fn order(&self, order: Do) {
        let _ = self.orders.unbounded_send(order);
    }

    pub fn load(&mut self, html: &str, scripts: bool, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        let content = Content {
            html: html.into(),
            scripts,
            roots,
            within: self.about.within.clone(),
        };
        // As in VS Code, the same text again changes nothing.
        if self.content.as_ref() == Some(&content) {
            return;
        }
        self.problem = None;
        if self.made {
            self.order(Do::Load(content.clone()));
        }
        self.content = Some(content);
        cx.notify();
    }

    /// A message for the page. One that is not there gets none, except before it is first
    /// shown.
    pub fn post(&mut self, json: String) {
        if self.made {
            return self.order(Do::Post(json));
        }
        let size: usize = self.early.iter().map(String::len).sum();
        let fits = self.early.len() < limits::WAITING && size + json.len() <= limits::WAITING_BYTES;
        // Ended meanwhile, it would hear of old things only.
        if (self.seen.0 || !self.was_made) && fits {
            self.early.push_back(json);
        }
    }

    /// It begins in a tab behind others.
    pub fn stay_behind(&mut self, cx: &mut Context<Self>) {
        self.seen = (false, false);
        cx.emit(WebPageEvent::Seen {
            visible: false,
            active: false,
        });
    }

    /// Shows why there is no page any more.
    pub fn end(&mut self, why: SharedString, cx: &mut Context<Self>) {
        self.stop();
        self.problem = Some(why);
        cx.notify();
    }

    fn stop(&mut self) {
        self.order(Do::End);
        self.made = false;
        self.place = None;
        self.lingering = None;
    }

    /// Since when it goes on out of sight, if it does. Those never seen count as longest.
    pub fn kept_since(&self) -> Option<Option<Instant>> {
        (self.made && self.about.retain && !self.seen.0).then_some(self.hidden_since)
    }

    /// Ends one that goes on out of sight. It starts afresh when it is shown.
    pub fn drop_kept(&mut self) {
        self.stop();
    }

    /// What it stored with `setState`, as JSON.
    pub fn state(&self) -> Option<&str> {
        self.state.as_deref()
    }

    /// Starts it with what it stored in the last session; given before it is made.
    pub fn restore_state(&mut self, state: Option<String>) {
        self.state = state;
    }

    fn hear(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Message { json, by_user } => cx.emit(WebPageEvent::Said { json, by_user }),
            Event::State(state) => self.state = Some(state),
            Event::Link(link) => cx.emit(WebPageEvent::Link(link)),
            Event::Key(key) if self.about.custom.is_some() && self.saves(&key) => {
                self.focus_handle.focus(window, cx);
                cx.emit(WebPageEvent::File(FileDo::Save));
            }
            Event::Undo { redo } => cx.emit(WebPageEvent::File(match redo {
                true => FileDo::Redo,
                false => FileDo::Undo,
            })),
            Event::Key(key) => {
                self.focus_handle.focus(window, cx);
                let keystroke = Keystroke {
                    modifiers: Modifiers {
                        control: key.control,
                        alt: key.alt,
                        shift: key.shift,
                        platform: key.platform,
                        function: false,
                    },
                    key: key.key,
                    key_char: None,
                };
                // The view may be what the shortcut acts on.
                window.defer(cx, |window, cx| {
                    window.dispatch_keystroke(keystroke, cx);
                });
                cx.notify();
            }
            Event::Focused => {
                self.shared.entering.set(false);
                let has = (self.shared.page.try_borrow())
                    .is_ok_and(|page| page.as_ref().is_some_and(Page::has_keyboard));
                if has {
                    self.focus_handle.focus(window, cx);
                    cx.emit(WebPageEvent::Entered);
                }
            }
            Event::Failed(why) => self.end(why.into(), cx),
        }
    }

    // --------------------------------------------------------------- where it is

    /// Before a frame: forgets where it was.
    pub fn begin_frame(&self) {
        self.painted.set(None);
    }

    /// After a frame: puts the page where it was drawn. `covered`: the editor asks something
    /// or something is being dragged, and no page may be in the way. `above`: menus and the
    /// like.
    pub fn settle(
        &mut self,
        covered: bool,
        above: &[Bounds<Pixels>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let painted = (self.painted.get()).filter(|(_, seen)| !seen.is_empty());
        let focused = self.focus_handle.is_focused(window);
        let seen = (painted.is_some(), painted.is_some() && focused);
        if self.seen != seen {
            if self.seen.0 != seen.0 {
                self.hidden_since = (!seen.0).then(Instant::now);
            }
            self.seen = seen;
            let (visible, active) = seen;
            cx.emit(WebPageEvent::Seen { visible, active });
        }
        let Some((bounds, in_sight)) = painted else {
            self.put(None);
            if self.made && !self.about.retain && self.lingering.is_none() {
                self.lingering = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(LINGER).await;
                    this.update(cx, |this, _| {
                        this.order(Do::End);
                        this.made = false;
                    })
                    .ok();
                }));
            }
            return;
        };
        self.lingering = None;
        self.make(window);
        if !self.made {
            return;
        }
        self.dress();
        self.learn_keys(cx);
        let scale = window.scale_factor();
        self.put((!covered).then(|| {
            Place {
                whole: area(bounds, scale),
                seen: area(in_sight, scale),
                holes: (above.iter())
                    .map(|above| above.intersect(&in_sight))
                    .filter(|hole| !hole.is_empty())
                    .map(|hole| area(hole, scale))
                    .collect(),
                zoom: f64::from(f32::from(window.rem_size()) / theme::BASE_REM),
            }
        }));
        // A half typed chord goes on in the editor.
        let its = focused && !covered && !window.has_pending_keystrokes();
        if window.is_window_active() {
            self.order(Do::Keyboard(its));
        }
    }

    fn put(&mut self, place: Option<Place>) {
        if self.place != place {
            self.place = place.clone();
            self.order(Do::Place(place));
        }
    }

    /// Makes the page, if there is something to show and it is not there.
    fn make(&mut self, window: &Window) {
        let Some(content) = self.content.clone() else {
            return;
        };
        if self.made || self.problem.is_some() {
            return;
        }
        let parent = match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
            _ => 0,
        };
        let full = self.about.access == Access::Full;
        let Some(folder) = settings::config_dir() else {
            return;
        };
        (self.made, self.was_made) = (true, true);
        self.place = None;
        self.dressed = Some(theme::active());
        self.order(Do::Make(Box::new(Options {
            parent,
            // What pages with the network leave behind, those without never see.
            folder: (folder.join("web-pages")).join(if full { "full" } else { "limited" }),
            network: full,
            site: Site::new(&self.about.extension, full),
            content,
            state: self.state.clone(),
            look: look(&theme::active(), self.about.in_view),
            undo: self.about.custom.is_some(),
        })));
        for json in std::mem::take(&mut self.early) {
            self.order(Do::Post(json));
        }
    }

    fn dress(&mut self) {
        let active = theme::active();
        if !(self.dressed.as_ref()).is_some_and(|known| Arc::ptr_eq(known, &active)) {
            self.order(Do::Dress(look(&active, self.about.in_view)));
            self.dressed = Some(active);
        }
    }

    fn learn_keys(&mut self, cx: &App) {
        let keymap = keymap::current(cx);
        if !(self.keymap.as_ref()).is_some_and(|known| Arc::ptr_eq(known, &keymap)) {
            *self.shared.taken.borrow_mut() = first_strokes(&keymap);
            self.keymap = Some(keymap);
        }
    }
}

fn area(bounds: Bounds<Pixels>, scale: f32) -> Area {
    let at = |length: Pixels| (f32::from(length) * scale).round() as i32;
    Area {
        left: at(bounds.left()),
        top: at(bounds.top()),
        right: at(bounds.right()),
        bottom: at(bounds.bottom()),
    }
}

/// Colors of VS Code that our themes don't name, and the one that stands in for each.
const STAND_INS: [(&str, &str); 44] = [
    ("foreground", "editor.foreground"),
    ("disabledForeground", "descriptionForeground"),
    ("errorForeground", "editorError.foreground"),
    ("icon.foreground", "editor.foreground"),
    ("widget.border", "input.border"),
    ("sideBar.foreground", "editor.foreground"),
    ("sideBarTitle.foreground", "editor.foreground"),
    ("sideBarSectionHeader.foreground", "editor.foreground"),
    ("sideBarSectionHeader.border", "panel.border"),
    ("sideBar.border", "panel.border"),
    ("panel.background", "sideBar.background"),
    ("editorGroup.border", "panel.border"),
    ("editorWidget.background", "editorHoverWidget.background"),
    ("editorWidget.foreground", "editorHoverWidget.foreground"),
    ("editorWidget.border", "editorHoverWidget.border"),
    ("input.foreground", "editor.foreground"),
    ("input.placeholderForeground", "descriptionForeground"),
    ("inputOption.activeForeground", "editor.foreground"),
    ("inputOption.activeBorder", "focusBorder"),
    ("inputValidation.errorBorder", "editorError.foreground"),
    ("inputValidation.warningBorder", "editorWarning.foreground"),
    ("inputValidation.infoBorder", "editorInfo.foreground"),
    ("dropdown.background", "input.background"),
    ("dropdown.foreground", "editor.foreground"),
    ("dropdown.border", "input.border"),
    ("dropdown.listBackground", "menu.background"),
    ("checkbox.background", "input.background"),
    ("checkbox.foreground", "editor.foreground"),
    ("checkbox.border", "input.border"),
    ("button.hoverBackground", "button.background"),
    ("button.secondaryBackground", "input.background"),
    ("button.secondaryForeground", "editor.foreground"),
    ("button.secondaryHoverBackground", "list.hoverBackground"),
    ("badge.background", "button.background"),
    ("badge.foreground", "button.foreground"),
    ("progressBar.background", "button.background"),
    ("toolbar.hoverBackground", "list.hoverBackground"),
    ("textLink.activeForeground", "textLink.foreground"),
    ("textPreformat.foreground", "editor.foreground"),
    ("textPreformat.background", "textCodeBlock.background"),
    ("list.activeSelectionForeground", "editor.foreground"),
    ("list.hoverForeground", "editor.foreground"),
    (
        "scrollbarSlider.hoverBackground",
        "scrollbarSlider.background",
    ),
    (
        "scrollbarSlider.activeBackground",
        "scrollbarSlider.background",
    ),
];

/// For what a page does not style itself.
const STYLE: &str = "\
html { background: var(--knurl-behind); scrollbar-color: var(--vscode-scrollbarSlider-background) transparent; }
body { margin: 0; padding: 0 20px; color: var(--vscode-foreground); overscroll-behavior: none;
  font: var(--vscode-font-weight) var(--vscode-font-size) var(--vscode-font-family); }
a, a code { color: var(--vscode-textLink-foreground); }
a:hover { color: var(--vscode-textLink-activeForeground); }
:focus-visible { outline: 1px solid var(--vscode-focusBorder); outline-offset: -1px; }
code, pre { font-family: var(--vscode-editor-font-family); }
code { color: var(--vscode-textPreformat-foreground); }
img, video { max-width: 100%; }";

/// The theme as pages know it from VS Code.
fn look(theme: &Theme, in_view: bool) -> Look {
    let mut colors = theme.all_colors();
    for (name, stand_in) in STAND_INS {
        if !colors.contains_key(name) {
            let color = theme.color(stand_in);
            colors.insert(name.into(), color);
        }
    }
    let byte = |part: f32| (part.clamp(0., 1.) * 255.).round() as u8;
    let mut variables: BTreeMap<String, String> = (colors.into_iter())
        .map(|(name, color)| {
            let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(byte);
            let name = format!("--vscode-{}", name.replace('.', "-"));
            (name, format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
        })
        .collect();
    let behind = match in_view {
        true => "sideBar.background",
        false => "editor.background",
    };
    let more = [
        (
            "--knurl-behind",
            format!("var(--vscode-{})", behind.replace('.', "-")),
        ),
        (
            "--vscode-font-family",
            format!("\"{}\", sans-serif", theme::UI_FONT_FAMILY),
        ),
        ("--vscode-font-size", format!("{}px", theme::UI_FONT_SIZE)),
        ("--vscode-font-weight", "normal".into()),
        (
            "--vscode-editor-font-family",
            format!("\"{}\", monospace", theme::FONT_FAMILY),
        ),
        (
            "--vscode-editor-font-size",
            format!("{}px", theme::FONT_SIZE),
        ),
        ("--vscode-editor-font-weight", "normal".into()),
    ];
    variables.extend(more.map(|(name, value)| (name.to_owned(), value)));
    let color = theme.color(behind);
    Look {
        kind: match theme.appearance {
            theme::Appearance::Dark => "vscode-dark",
            theme::Appearance::Light => "vscode-light",
        },
        name: theme.name.clone(),
        background: [color.r, color.g, color.b].map(byte),
        variables,
        style: STYLE.into(),
    }
}

impl Focusable for PageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = match self.about.in_view {
            true => theme::panel_background(),
            false => theme::background(),
        };
        let whole = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .track_focus(&self.focus_handle)
            .key_context("WebPage")
            // Said by us, above the page: whatever it looks like, it is not the editor.
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .px_2()
                    .py(scaled(2.))
                    .border_b_1()
                    .border_color(theme::border())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(scaled(11.))
                    .text_color(theme::muted_foreground())
                    .child(match &self.about.custom {
                        Some(name) if !name.is_empty() => {
                            format!("{name}, an editor of {}", self.about.from)
                        }
                        _ => format!("Web page of {}", self.about.from),
                    }),
            );
        if let Some(problem) = &self.problem {
            let again = ui::button("page-again", "Load Again", true).on_click(cx.listener(
                |this, _, _, cx| {
                    this.problem = None;
                    cx.notify();
                },
            ));
            return whole.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .text_color(theme::muted_foreground())
                    .child(problem.clone())
                    .when(self.content.is_some(), |d| d.child(again)),
            );
        }
        let painted = self.painted.clone();
        whole.child(
            canvas(
                move |bounds, window, _| {
                    let seen = bounds.intersect(&window.content_mask().bounds);
                    painted.set(Some((bounds, seen)));
                },
                |_, _, _, _| {},
            )
            .flex_1()
            .min_h_0()
            .w_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, modifiers: &str) -> Key {
        Key {
            key: name.into(),
            control: modifiers.contains('c'),
            alt: modifiers.contains('a'),
            shift: modifiers.contains('s'),
            platform: false,
        }
    }

    #[test]
    fn typing_stays_with_the_page_and_shortcuts_with_the_editor() {
        let taken = first_strokes(&Keymap::resolve(keymap::Os::Windows, &[], Vec::new()));
        for (name, modifiers) in [
            ("p", "cs"),
            ("p", "c"),
            ("w", "c"),
            // Begins chords.
            ("k", "c"),
            ("tab", "c"),
            ("f1", ""),
        ] {
            assert!(takes(&taken, &key(name, modifiers)), "{modifiers} {name}");
        }
        for (name, modifiers) in [
            ("a", ""),
            ("a", "s"),
            ("enter", ""),
            ("enter", "c"),
            ("escape", ""),
            ("tab", ""),
            ("a", "c"),
            ("c", "c"),
            ("v", "c"),
            ("z", "c"),
            ("z", "cs"),
            ("left", "c"),
            ("left", "cs"),
            ("backspace", "c"),
            ("f", ""),
            // Names of more than one byte, from other keyboards.
            ("é", ""),
            ("é", "c"),
            ("ü", "cs"),
            ("ü", "a"),
        ] {
            assert!(!takes(&taken, &key(name, modifiers)), "{modifiers} {name}");
        }
    }

    #[test]
    fn save_in_the_editor_of_a_file_is_the_users_shortcut() {
        let keymap = Keymap::resolve(keymap::Os::Windows, &[], Vec::new());
        assert!(is_save(&keymap, &key("s", "c")));
        assert!(!is_save(&keymap, &key("s", "cs")) && !is_save(&keymap, &key("s", "")));
        // The user's own: Ctrl+S is then something else.
        let entries = [
            keymap::user::UserEntry {
                key: Some("ctrl+alt+s".into()),
                command: SAVE.into(),
                when: None,
                has_args: false,
            },
            keymap::user::UserEntry {
                key: Some("ctrl+s".into()),
                command: format!("-{SAVE}"),
                when: None,
                has_args: false,
            },
        ];
        let keymap = Keymap::resolve(keymap::Os::Windows, &entries, Vec::new());
        assert!(is_save(&keymap, &key("s", "ca")));
        assert!(!is_save(&keymap, &key("s", "c")));
    }

    #[test]
    fn a_page_looks_like_the_editor() {
        for theme in theme::builtin_themes() {
            let look = look(theme, true);
            let get = |name: &str| look.variables[name].as_str();
            for (name, _) in STAND_INS {
                // The color for keys nobody knows.
                let value = get(&format!("--vscode-{}", name.replace('.', "-")));
                assert_ne!(value, "#ff00ffff", "{name}");
            }
            let [r, g, b] = look.background;
            assert_eq!(
                get("--vscode-sideBar-background"),
                format!("#{r:02x}{g:02x}{b:02x}ff")
            );
        }
    }
}
