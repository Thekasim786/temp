//! The Welcome page: shown at startup (unless turned off) and on first run. Start
//! actions, recent folders, and a short setup: theme, shortcuts, the command palette.
//! Features that are not built yet are named plainly, without buttons.

use std::path::PathBuf;

use gpui::{
    Action, App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, SharedString, Window,
    div, prelude::*, px, svg,
};

use crate::actions::{
    CommandPalette, NewFile, OpenFile, OpenFolder, OpenKeyboardShortcuts, OpenRecent,
};
use ui::theme::{self, scaled};
use ui::{Icon, theme::Appearance};

/// Recent folders listed on the page (the rest are under "More…").
const SHOWN_RECENT: usize = 6;

pub enum WelcomeEvent {
    OpenFolder(PathBuf),
    /// A theme by name.
    PickTheme(SharedString),
    SetShowOnStartup(bool),
}

pub struct Welcome {
    focus_handle: FocusHandle,
    recent_folders: Vec<PathBuf>,
    show_on_startup: bool,
}

impl EventEmitter<WelcomeEvent> for Welcome {}

impl Focusable for Welcome {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Welcome {
    pub fn new(
        recent_folders: Vec<PathBuf>,
        show_on_startup: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            recent_folders,
            show_on_startup,
        }
    }

    pub fn set_recent_folders(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.recent_folders = folders;
        cx.notify();
    }

    fn render_start(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let keymap = keymap::current(cx);
        let link = |id: &'static str,
                    label: &'static str,
                    command: &'static str,
                    action: Box<dyn Action>| {
            let keys = keymap.label_for_id(command).cloned().unwrap_or_default();
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_3()
                .py_1()
                .cursor_pointer()
                .text_color(theme::focus_border())
                .hover(|d| d.underline())
                .child(label)
                .child(
                    div()
                        .text_size(scaled(12.))
                        .text_color(theme::muted_foreground())
                        .child(keys),
                )
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        section("Start", Some(300.))
            .child(link(
                "welcome-new-file",
                "New File…",
                "workbench.action.files.newUntitledFile",
                Box::new(NewFile),
            ))
            .child(link(
                "welcome-open-file",
                "Open File…",
                "workbench.action.files.openFile",
                Box::new(OpenFile),
            ))
            .child(link(
                "welcome-open-folder",
                "Open Folder…",
                "workbench.action.files.openFolder",
                Box::new(OpenFolder),
            ))
            .child(link(
                "welcome-clone",
                "Clone Repository…",
                "git.clone",
                Box::new(crate::actions::git_cmd::Clone),
            ))
            .child(div().h(scaled(20.)))
            .child(heading("Recent"))
            .when(self.recent_folders.is_empty(), |d| {
                d.child(
                    div()
                        .text_color(theme::muted_foreground())
                        .child("Folders you open will be listed here."),
                )
            })
            .children(
                self.recent_folders
                    .iter()
                    .take(SHOWN_RECENT)
                    .enumerate()
                    .map(|(i, path)| {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        let parent = path
                            .parent()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        let path = path.clone();
                        div()
                            .id(("welcome-recent", i))
                            .flex()
                            .gap_3()
                            .py_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(WelcomeEvent::OpenFolder(path.clone()))
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::focus_border())
                                    .hover(|d| d.underline())
                                    .child(name),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_color(theme::muted_foreground())
                                    .child(parent),
                            )
                    }),
            )
            .when(self.recent_folders.len() > SHOWN_RECENT, |d| {
                d.child(link(
                    "welcome-more-recent",
                    "More…",
                    "workbench.action.openRecent",
                    Box::new(OpenRecent),
                ))
            })
    }

    fn render_setup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let keymap = keymap::current(cx);
        let keys =
            |id: &str| -> SharedString { keymap.label_for_id(id).cloned().unwrap_or_default() };
        let active = theme::active();
        let swatches = theme::builtin_themes().iter().enumerate().map(|(i, t)| {
            let selected = t.name == active.name;
            let name = SharedString::from(&t.name);
            let kind = match t.appearance {
                Appearance::Dark => "Dark",
                Appearance::Light => "Light",
            };
            div()
                .id(("welcome-theme", i))
                .w(scaled(104.))
                .flex()
                .flex_col()
                .gap_1()
                .cursor_pointer()
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(WelcomeEvent::PickTheme(name.clone()))
                }))
                .child(
                    // A tiny picture of the theme: background, a few "code" lines, accent.
                    div()
                        .h(scaled(64.))
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .rounded_md()
                        .border_2()
                        .border_color(if selected {
                            theme::focus_border()
                        } else {
                            theme::border()
                        })
                        .bg(t.color("editor.background"))
                        .child(
                            div()
                                .w(scaled(60.))
                                .h(px(4.))
                                .bg(t.color("activityBar.activeBorder")),
                        )
                        .child(
                            div()
                                .w(scaled(86.))
                                .h(px(4.))
                                .bg(t.color("editor.foreground")),
                        )
                        .child(
                            div()
                                .w(scaled(48.))
                                .h(px(4.))
                                .bg(t.color("editorLineNumber.foreground")),
                        )
                        .child(
                            div()
                                .w(scaled(70.))
                                .h(px(4.))
                                .bg(t.color("editor.foreground")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .text_size(scaled(12.))
                        .child(t.name.clone())
                        .child(div().text_color(theme::muted_foreground()).child(kind)),
                )
        });

        section("Get Started", None)
            .child(step(
                "Choose a color theme",
                "Click one to use it. The Extensions view has more: VS Code themes work here.",
            ))
            .child(div().flex().flex_wrap().gap_3().pb_4().children(swatches))
            .child(step(
                "Your VS Code shortcuts work here",
                "The defaults match VS Code. You can see and change them, or paste your own keybindings.json.",
            ))
            .child(
                div().pb_4().flex().child(
                    button("welcome-shortcuts", "Open Keyboard Shortcuts", keys("workbench.action.openGlobalKeybindings"))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(OpenKeyboardShortcuts), cx)
                        }),
                ),
            )
            .child(step(
                "Every command, one search away",
                "The command palette finds any command by name.",
            ))
            .child(
                div().pb_4().flex().child(
                    button("welcome-palette", "Show All Commands", keys("workbench.action.showCommands"))
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(CommandPalette), cx)),
                ),
            )
            .child(coming(
                Icon::SourceControl,
                "GitHub",
                "Clone a repository above; commits, branches, pull and push are in Source Control \
                 (Ctrl+Shift+G). Signing in to GitHub and publishing: coming in a later version.",
            ))
            .child(coming(
                Icon::Sparkle,
                "AI agents",
                "Work with Claude Code, OpenCode, Gemini CLI or Codex in the agent panel on the \
                 right (Ctrl+Alt+B), or use Knurl Agent there with your own API key.",
            ))
    }
}

/// The Start column keeps a fixed width; Get Started takes the rest.
fn section(title: &'static str, fixed_width: Option<f32>) -> gpui::Div {
    div()
        .map(|d| match fixed_width {
            Some(w) => d.flex_none().w(scaled(w)),
            None => d.flex_1().min_w(scaled(440.)),
        })
        .flex()
        .flex_col()
        .child(heading(title))
}

fn heading(title: &'static str) -> impl IntoElement {
    div()
        .pb_2()
        .text_size(scaled(18.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::foreground())
        .child(title)
}

fn step(title: &'static str, text: &'static str) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .pb_2()
        .child(div().text_color(theme::foreground()).child(title))
        .child(
            div()
                .text_size(scaled(12.))
                .text_color(theme::muted_foreground())
                .child(text),
        )
}

fn coming(icon: Icon, title: &'static str, text: &'static str) -> impl IntoElement {
    div()
        .flex()
        .gap_3()
        .pb_3()
        .child(
            svg()
                .path(icon.path())
                .size(scaled(18.))
                .flex_none()
                .text_color(theme::muted_foreground()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text_color(theme::muted_foreground()).child(title))
                .child(
                    div()
                        .text_size(scaled(12.))
                        .text_color(theme::muted_foreground())
                        .child(text),
                ),
        )
}

fn button(id: &'static str, label: &'static str, keys: SharedString) -> gpui::Stateful<gpui::Div> {
    ui::button(id, label, true).when(!keys.is_empty(), |d| {
        d.child(div().text_size(scaled(12.)).opacity(0.8).child(keys))
    })
}

impl Render for Welcome {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show = self.show_on_startup;
        div()
            .id("welcome")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .bg(theme::background())
            .child(
                div()
                    .max_w(scaled(1000.))
                    .mx_auto()
                    .px_8()
                    .py(scaled(48.))
                    .flex()
                    .flex_col()
                    .gap_8()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(scaled(32.))
                                    .text_color(theme::foreground())
                                    .child("Knurl"),
                            )
                            .child(
                                div()
                                    .text_size(scaled(15.))
                                    .text_color(theme::muted_foreground())
                                    .child("A fast, native code editor."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(scaled(48.))
                            .child(self.render_start(cx))
                            .child(self.render_setup(cx)),
                    )
                    .child(
                        div()
                            .id("welcome-show-on-startup")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .text_color(theme::muted_foreground())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.show_on_startup = !show;
                                cx.emit(WelcomeEvent::SetShowOnStartup(!show));
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(scaled(16.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(theme::input_border())
                                    .bg(theme::input_background())
                                    .text_size(scaled(12.))
                                    .text_color(theme::foreground())
                                    .child(if show { "✓" } else { "" }),
                            )
                            .child("Show welcome page on startup"),
                    ),
            )
    }
}
