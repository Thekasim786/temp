//! What programs of extensions ask of the window, and running their commands.
//!
//! An extension may ask at any time, so it never gets between the user and their work: a
//! question that comes while the user waits for one of its commands is asked at once; any
//! other waits in the status bar until it is clicked. What an extension without full access
//! may do out of the blue is less than what it may do for the user (see each arm of
//! [`Workspace::extension_asks`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use editor::Editor;
use extensions::Access;
use extensions::programs::one_line;
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, PathPromptOptions, PromptButton,
    PromptLevel, SharedString, Subscription, Task, Window, div, prelude::*,
};
use lsp::lsp_types::{Position, Range};
use lsp::position::{Encoding, from_lsp, range_from_lsp};
use lsp::{registry, uri};
use serde_json::{Value, json};
use settings::Settings;
use ui::theme;

use super::extension_tasks::Approval;
use super::extension_terminals::{PseudoAsked, Wanted};
use super::{Asking, Workspace};
use crate::SidebarView;
use crate::actions::RunExtension;
use crate::debugger::console::Kind;
use crate::extension_menus;
use crate::extension_views::{ExtensionViews, ViewsEvent};
use crate::extensions::Extensions;
use crate::language_servers::{
    ActiveEditor, Ask, EditorState, HostItem, HostReply, HostRequest, LanguageServers, RunOn,
    ShowChannel,
};
use crate::output::{EXTENSIONS, Output};
use crate::quick_input::{ListItem, Pick};
use crate::untrusted_text;

/// Most questions that wait; what comes after them is answered with "nothing".
const MAX_WAITING: usize = 20;
const MAX_BUTTONS: usize = 6;
const MAX_CHOICES: usize = 2000;
/// Longest link shown and opened.
const MAX_LINK: usize = 2000;

/// A command of an extension's program, as the command palette lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtensionCommand {
    pub extension: SharedString,
    pub command: SharedString,
}

/// A question for the user, with whom to give the answer.
pub(super) enum Question {
    Host {
        ask: Box<Ask>,
        reply: Rc<HostReply>,
    },
    /// Whether to run a task an extension asks for.
    Task(Box<Approval>),
}

#[derive(Default)]
pub(super) struct ExtensionQuestions {
    waiting: VecDeque<Question>,
    /// One is on the screen.
    asking: bool,
}

/// Commands of the editor extensions may run: moving around, editing the document in view
/// and showing parts of the window. Nothing that runs a program, reads the clipboard or
/// changes what is trusted.
const COMMANDS_FOR_THEM: [&str; 10] = [
    "editor.action.",
    "editor.fold",
    "editor.unfold",
    "editor.toggleFold",
    "cursor",
    "actions.find",
    "workbench.action.files.save",
    "workbench.action.navigate",
    "workbench.action.output",
    "workbench.view.",
];
const EXACT_COMMANDS_FOR_THEM: [&str; 5] = [
    "undo",
    "redo",
    "workbench.action.closeActiveEditor",
    "workbench.action.openSettingsJson",
    "workbench.action.showCommands",
];

fn may_run(command: &str) -> bool {
    !command.to_ascii_lowercase().contains("clipboard")
        && (EXACT_COMMANDS_FOR_THEM.contains(&command)
            || (COMMANDS_FOR_THEM.iter()).any(|start| command.starts_with(start)))
}

/// Whether `command` writes the user's files (Save, Save All, ...).
fn writes_files(command: &str) -> bool {
    command.starts_with("workbench.action.files.")
}

/// Whether an extension may change the setting `key`, which it says is one of its own. With
/// limits it can't touch what the editor or a language server acts on: several of those
/// name programs to start.
fn may_configure(key: &str, access: Access) -> bool {
    let section = key
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    // For no one: these say what extensions and agents may do.
    if ["extensions", "agent", "agents"].contains(&section.as_str()) {
        return false;
    }
    if access == Access::Full {
        return true;
    }
    const OURS: [&str; 31] = [
        "breadcrumbs",
        "clangd",
        "debug",
        "deno",
        "diffeditor",
        "editor",
        "errorlens",
        "eslint",
        "explorer",
        "files",
        "git",
        "go",
        "java",
        "javascript",
        "json",
        "languageservers",
        "launch",
        "outline",
        "prettier",
        "python",
        "runcode",
        "rust",
        "search",
        "security",
        "knurl",
        "tasks",
        "terminal",
        "typescript",
        "window",
        "workbench",
        "yaml",
    ];
    let is_server = |spec: &lsp::ServerSpec| {
        spec.id.eq_ignore_ascii_case(&section) || spec.program.eq_ignore_ascii_case(&section)
    };
    !key.starts_with('[')
        && !OURS.contains(&section.as_str())
        && !registry::SERVERS.iter().any(is_server)
        && !registry::BESIDE.iter().any(is_server)
}

/// The address behind a link of an extension, if it is one for a browser or a mail program.
fn link(text: &str) -> Option<url::Url> {
    let link = url::Url::parse(text).ok()?;
    let fits = link.as_str().len() <= MAX_LINK;
    (fits && matches!(link.scheme(), "https" | "http" | "mailto")).then_some(link)
}

/// Text of an extension over several lines.
fn paragraph(text: &str, max: usize) -> String {
    let text: String = text.chars().take(max).collect();
    untrusted_text::clean(&text).trim().to_owned()
}

fn position([line, column]: [u32; 2]) -> Position {
    Position::new(line, column)
}

impl Workspace {
    pub(super) fn watch_extension_hosts(
        servers: &Entity<LanguageServers>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 3] {
        [
            Self::watch_web_pages(servers, window, cx),
            cx.subscribe_in(
                servers,
                window,
                |this, _, event: &HostRequest, window, cx| {
                    this.extension_asks(event.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                servers,
                window,
                |this, _, event: &ShowChannel, window, cx| {
                    this.show_output_channel(event.0.clone(), window, cx);
                },
            ),
        ]
    }

    /// Tells extensions what is in front (called on every render: cheap when no extension
    /// runs, and nothing is sent when nothing changed).
    pub(super) fn sync_extension_hosts(&mut self, cx: &mut Context<Self>) {
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        if !servers.read(cx).has_hosts() {
            return;
        }
        let shown =
            |editor: Option<Entity<Editor>>| editor.filter(|e| !e.read(cx).is_read_only(cx));
        let active = shown(self.active_editor(cx)).map(|editor| {
            let editor = editor.read(cx);
            let selections = editor.selections();
            let main = selections.primary_index();
            let mut all = selections.all().to_vec();
            all.swap(0, main);
            let line = editor.rope().char_to_line(all[0].head);
            let indent = editor.buffer().read(cx).style().indent;
            ActiveEditor {
                buffer: editor.buffer().entity_id(),
                version: editor.version(),
                selections: all,
                lines: editor.visible_lines().unwrap_or((line, line)),
                tab_size: indent.size(),
                spaces: !indent.tabs,
            }
        });
        let visible = self.groups.iter().filter_map(|group| {
            let editor = group.tabs.get(group.active)?.doc_editor()?;
            Some(editor.read(cx).buffer().entity_id())
        });
        let state = EditorState {
            active,
            visible: visible.collect(),
            dark: theme::appearance() == theme::Appearance::Dark,
        };
        servers.update(cx, |servers, cx| servers.tell_editor(state, cx));
    }

    // ------------------------------------------------------------------- commands

    pub(super) fn extension_commands(&self, cx: &App) -> Vec<ListItem> {
        let Some(store) = Extensions::global(cx) else {
            return Vec::new();
        };
        let programs = store.read(cx).programs();
        if !programs.on() {
            return Vec::new();
        }
        let keymap = keymap::current(cx);
        let none = Vec::new();
        let commands = programs.list.iter().flat_map(|p| {
            let commands = p.program.commands.iter();
            let listed =
                commands.filter(|c| extension_menus::in_palette(&p.program, &c.id, &none, cx));
            listed.map(|command| ListItem {
                label: command.title.clone().into(),
                detail: match command.title.contains(": ") {
                    true => command.title.clone().into(),
                    false => format!("{}: {}", p.name, command.title).into(),
                },
                tag: keymap.label_for_id(&command.id).cloned(),
                pick: Pick::Extension(ExtensionCommand {
                    extension: p.id.clone().into(),
                    command: command.id.clone().into(),
                }),
            })
        });
        commands.collect()
    }

    pub(super) fn run_extension_action(
        &mut self,
        action: &RunExtension,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run = ExtensionCommand {
            extension: action.extension.clone().into(),
            command: action.command.clone().into(),
        };
        self.run_extension(&run, cx);
    }

    pub(super) fn run_extension(&mut self, run: &ExtensionCommand, cx: &mut Context<Self>) {
        self.run_extension_on(run, &RunOn::Nothing, cx);
    }

    /// Runs a command for something it was chosen on in a menu.
    pub(super) fn run_extension_on(
        &mut self,
        run: &ExtensionCommand,
        on: &RunOn,
        cx: &mut Context<Self>,
    ) {
        let store = Extensions::global(cx);
        let name = store.and_then(|store| {
            let program = store.read(cx).programs().running(&run.extension)?;
            Some(program.name.clone())
        });
        // The keymap and the palette list only what is there, but may be a moment old.
        let (Some(name), Some(servers)) = (name, LanguageServers::global(cx)) else {
            return self.notify_message("This extension does not run any more.".into(), cx);
        };
        self.sync_extension_hosts(cx);
        let done = servers.update(cx, |servers, cx| {
            servers.run_extension(&run.extension, &run.command, on, cx)
        });
        self.tell_failure(name, done, cx);
    }

    fn tell_failure(
        &mut self,
        name: SharedString,
        done: Task<Result<Value, String>>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if let Err(why) = done.await {
                this.update(cx, |this, cx| {
                    this.notify_message(format!("{name}: {why}"), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    // ---------------------------------------------------------------------- views

    pub(super) fn watch_extension_views(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<ExtensionViews>, Subscription) {
        let views = cx.new(ExtensionViews::new);
        cx.observe(&views, |_, _, cx| cx.notify()).detach();
        let events = cx.subscribe_in(&views, window, |this, _, event, window, cx| match event {
            ViewsEvent::Menu {
                position,
                entries,
                on,
            } => this.extension_menu(*position, entries.clone(), on, cx),
            ViewsEvent::Link { extension, target } => {
                this.follow_view_link(extension, target, window, cx)
            }
            ViewsEvent::Message(message) => this.notify_message(message.clone(), cx),
            ViewsEvent::PluginRows(id) => this.make_plugin_view(id, cx),
            ViewsEvent::PluginClick(id, click) => this.follow_plugin_click(id, click, window, cx),
        });
        (views, events)
    }

    /// Whether the views are on the screen (called on every render: cheap when that is not
    /// new).
    pub(super) fn sync_extension_views(&mut self, cx: &mut Context<Self>) {
        let shown = self.sidebar_visible
            && self.zen.is_none()
            && self.sidebar_view == SidebarView::ExtensionViews;
        let views = self.extension_views.0.clone();
        views.update(cx, |views, cx| views.set_shown(shown, cx));
    }

    /// A link in what an extension says while its view is empty: a command of its own, one
    /// extensions may run, or an address. The user has just clicked it, and its tooltip
    /// says where it leads.
    fn follow_view_link(
        &mut self,
        extension: &SharedString,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(command) = target.strip_prefix("command:") else {
            match link(target) {
                Some(link) => cx.open_url(link.as_str()),
                None => self.notify_message("This link leads nowhere.".into(), cx),
            }
            return;
        };
        self.run_linked_command(extension, command, window, cx);
    }

    /// A link the user clicked in a web page. The page chose what it looks like, so the
    /// editor asks before it opens anything, and shows where it leads. `commands`: the
    /// extension lets its links run some.
    pub(super) fn follow_page_link(
        &mut self,
        extension: &SharedString,
        from: &SharedString,
        target: &str,
        commands: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(command) = target.strip_prefix("command:") {
            if commands {
                self.run_linked_command(extension, command, window, cx);
            }
            return;
        }
        // One that a page is made to click again and again does not queue up.
        let free = !self.extension_questions.asking && self.quick_input.is_none();
        if let Some(link) = link(target).filter(|_| free) {
            self.ask_to_open(link, from, None, window, cx);
        }
    }

    fn run_linked_command(
        &mut self,
        extension: &SharedString,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (command, arguments) = command.split_once('?').unwrap_or((command, ""));
        let arguments = match link_arguments(arguments) {
            Ok(arguments) => arguments,
            Err(why) => return self.notify_message(why.into(), cx),
        };
        let own = Extensions::global(cx).is_some_and(|store| {
            let program = store.read(cx).programs().running(extension);
            program.is_some_and(|p| p.program.commands.iter().any(|c| c.id == command))
        });
        if own {
            let run = ExtensionCommand {
                extension: extension.clone(),
                command: command.to_owned().into(),
            };
            let on = match arguments.is_empty() {
                true => RunOn::Nothing,
                false => RunOn::Arguments(arguments),
            };
            return self.run_extension_on(&run, &on, cx);
        }
        if !arguments.is_empty() {
            // The editor's own commands take none from a link: run without them, the
            // command would do something other than what the link says.
            let words = format!(
                "The link gives {} arguments, which Knurl's own commands don't take from links: it was not run.",
                one_line(command, 100)
            );
            return self.notify_message(words, cx);
        }
        const FOR_LINKS: [&str; 2] = [
            "workbench.action.files.openFolder",
            "workbench.action.files.openFile",
        ];
        let known = may_run(command) || FOR_LINKS.contains(&command);
        let action = known.then(|| crate::menus::build_action(command, cx));
        match action.flatten() {
            Some(action) => window.dispatch_action(action, cx),
            None => {
                let words = format!("Knurl has no command {}.", one_line(command, 100));
                self.notify_message(words, cx)
            }
        }
    }

    // ----------------------------------------------------------------- status bar

    /// What extensions show in the status bar, and their questions that wait.
    pub(super) fn extension_status_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(servers) = LanguageServers::global(cx) else {
            return Vec::new();
        };
        let item = |id: (&'static str, usize)| div().id(id).px_1().rounded_sm();
        let items: Vec<HostItem> = servers.read(cx).host_items().to_vec();
        let mut all: Vec<AnyElement> = (items.into_iter().enumerate())
            .map(|(i, shown)| {
                let (text, tooltip) = (shown.text.clone(), shown.tooltip.clone());
                item(("status-extension", i))
                    .tooltip(move |_, cx| ui::tooltip(tooltip.clone(), cx))
                    .when(shown.click, |d| {
                        d.cursor_pointer()
                            .hover(|d| d.bg(theme::status_bar_hover()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.click_extension_item(&shown, cx)
                            }))
                    })
                    .child(text)
                    .into_any_element()
            })
            .collect();
        let waiting = self.extension_questions.waiting.len();
        if waiting > 0 && !self.extension_questions.asking {
            let words = match waiting {
                1 => "1 question from an extension".to_owned(),
                n => format!("{n} questions from extensions"),
            };
            let waiting = item(("status-questions", 0))
                .cursor_pointer()
                .hover(|d| d.bg(theme::status_bar_hover()))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    if let Some(question) = this.extension_questions.waiting.pop_front() {
                        this.ask_now(question, window, cx);
                    }
                }))
                .child(words);
            all.push(waiting.into_any_element());
        }
        all
    }

    fn click_extension_item(&mut self, item: &HostItem, cx: &mut Context<Self>) {
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        self.sync_extension_hosts(cx);
        let done = servers.update(cx, |servers, cx| servers.click_item(item, cx));
        self.tell_failure(item.text.clone(), done, cx);
    }

    // ------------------------------------------------------------------ questions

    /// Shows a question now if the user waits for the extension, else in the status bar.
    pub(super) fn extension_question(
        &mut self,
        question: Question,
        acting: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Never in place of something else that asks.
        let free = !self.extension_questions.asking && self.quick_input.is_none();
        if acting && free {
            return self.ask_now(question, window, cx);
        }
        if self.extension_questions.waiting.len() < MAX_WAITING {
            self.extension_questions.waiting.push_back(question);
            cx.notify();
        }
    }

    fn ask_now(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        let (ask, reply) = match question {
            Question::Host { ask, reply } => (*ask, reply),
            Question::Task(approval) => return self.ask_to_run_task(*approval, window, cx),
        };
        match ask {
            Ask::Message {
                extension,
                severity,
                text,
                detail,
                buttons,
                ..
            } => {
                let level = match severity.as_str() {
                    "error" => PromptLevel::Critical,
                    "warning" => PromptLevel::Warning,
                    _ => PromptLevel::Info,
                };
                let mut answers: Vec<PromptButton> = (buttons.iter().take(MAX_BUTTONS))
                    .map(|button| match one_line(button, 60) {
                        empty if empty.is_empty() => PromptButton::new("\u{2026}"),
                        button => PromptButton::new(button),
                    })
                    .collect();
                let own = answers.len();
                answers.push(PromptButton::cancel("Close"));
                // Said by whom, so that no extension can speak for the editor.
                let title = format!("The extension {} says", one_line(&extension, 100));
                let mut words = paragraph(&text, 2000);
                if let Some(detail) = detail {
                    words = format!("{words}\n\n{}", paragraph(&detail, 4000));
                }
                let answer =
                    crate::questions::ask(level, &title, Some(&words), &answers, window, cx);
                self.when_answered(window, cx, async move |_, _| {
                    let chosen = answer.await.ok().filter(|chosen| *chosen < own);
                    reply.answer(json!(chosen));
                });
            }
            Ask::OpenLink { extension, uri } => {
                let Some(link) = link(&uri) else {
                    return reply.answer(json!(false));
                };
                self.ask_to_open(link, &extension, Some(reply), window, cx);
            }
            Ask::Pick {
                extension,
                title,
                many,
                items,
            } => {
                let ticked = (items.iter().take(MAX_CHOICES).enumerate())
                    .filter(|(_, item)| item.picked)
                    .map(|(index, _)| index)
                    .collect();
                let items: Vec<(String, String)> = (items.iter().take(MAX_CHOICES))
                    .map(|item| {
                        let detail = item.detail.as_deref().unwrap_or_default();
                        (one_line(&item.label, 300), one_line(detail, 300))
                    })
                    .collect();
                let title = one_line(title.as_deref().unwrap_or("choose one"), 200);
                let prompt = format!("{}: {title}", one_line(&extension, 100));
                if many {
                    let chosen = self.choose_some(items, ticked, prompt, window, cx);
                    self.when_answered(window, cx, async move |_, _| {
                        reply.answer(json!(chosen.await.ok()));
                    });
                    return;
                }
                let chosen = self.choose(items, prompt, window, cx);
                self.when_answered(window, cx, async move |_, _| {
                    reply.answer(json!(chosen.await.ok()));
                });
            }
            Ask::Input {
                extension,
                prompt,
                value,
                password,
            } => {
                let words = one_line(prompt.as_deref().unwrap_or("type a value"), 300);
                let asking = Asking {
                    prompt: Some(format!("{}: {words}", one_line(&extension, 100)).into()),
                    initial: value.map(|value| one_line(&value, 10_000)),
                    confirm: "Give",
                    confirm_empty: Some("Give nothing"),
                    masked: password,
                    ..Asking::default()
                };
                let typed = self.ask(asking, window, cx);
                self.when_answered(window, cx, async move |_, _| {
                    reply.answer(json!(typed.await.ok()));
                });
            }
            Ask::ChooseFiles {
                extension,
                title,
                files,
                folders,
                many,
            } => {
                let title = one_line(title.as_deref().unwrap_or("Open"), 60);
                let chosen = cx.prompt_for_paths(PathPromptOptions {
                    files,
                    directories: folders,
                    multiple: many,
                    // For whom, so that no extension can ask in the editor's name.
                    prompt: Some(format!("{}: {title}", one_line(&extension, 60)).into()),
                });
                self.when_answered(window, cx, async move |_, _| {
                    let chosen = chosen.await.ok().and_then(Result::ok).flatten();
                    reply.answer(json!(chosen));
                });
            }
            ask @ Ask::StartDebugging { .. } => self.ask_to_start_debugging(ask, reply, window, cx),
            Ask::ChooseNewFile { start, .. } => {
                let root = self.root(cx).unwrap_or_default();
                // A folder on another computer is not opened in the dialog: Windows would
                // offer the user's sign-in to it.
                let start = start.filter(|path| {
                    path.is_absolute() && !fileops::is_other_computer(path, Some(&root))
                });
                let folder = start.as_deref().and_then(Path::parent).unwrap_or(&root);
                let name = start.as_deref().and_then(Path::file_name);
                let name = name.map(|name| name.to_string_lossy().into_owned());
                let chosen = cx.prompt_for_new_path(folder, name.as_deref());
                self.when_answered(window, cx, async move |_, _| {
                    let chosen = chosen.await.ok().and_then(Result::ok).flatten();
                    reply.answer(json!(chosen));
                });
            }
            _ => {}
        }
    }

    /// Opens a link if the user agrees, and tells the extension that wanted it.
    fn ask_to_open(
        &mut self,
        link: url::Url,
        extension: &str,
        reply: Option<Rc<HostReply>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Open this link for {}?", one_line(extension, 100));
        let detail = untrusted_text::clean(link.as_str()).into_owned();
        let buttons = ["Open", "Cancel"];
        let answer = crate::questions::ask(
            PromptLevel::Info,
            &title,
            Some(&detail),
            &buttons,
            window,
            cx,
        );
        self.when_answered(window, cx, async move |_, cx| {
            let open = answer.await == Ok(0);
            if open {
                cx.update(|_, cx| cx.open_url(link.as_str())).ok();
            }
            if let Some(reply) = reply {
                reply.answer(json!(open));
            }
        });
    }

    /// Runs `answer`, during which no other question is asked.
    pub(super) fn when_answered(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        answer: impl AsyncFnOnce(gpui::WeakEntity<Self>, &mut gpui::AsyncWindowContext) + 'static,
    ) {
        self.extension_questions.asking = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            answer(this.clone(), cx).await;
            this.update(cx, |this, cx| {
                this.extension_questions.asking = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------------- requests

    fn extension_asks(&mut self, event: HostRequest, window: &mut Window, cx: &mut Context<Self>) {
        let HostRequest {
            host,
            access,
            acting,
            ask,
            reply,
        } = event;
        let full = access == Access::Full;
        let trusted_now = full || acting;
        match ask {
            Ask::Message {
                ref extension,
                ref severity,
                ref text,
                modal,
                ref buttons,
                ..
            } => {
                if buttons.is_empty() && !(modal && acting) {
                    let kind = match severity.as_str() {
                        "error" => Kind::Error,
                        "warning" => Kind::Warning,
                        _ => Kind::Info,
                    };
                    let name = one_line(extension, 100);
                    let line = format!("[{name}] {}", paragraph(text, 4000));
                    Output::write(EXTENSIONS, &line, kind, cx);
                    self.notify_message(format!("{name}: {}", one_line(text, 300)), cx);
                    return reply.answer(Value::Null);
                }
                self.extension_question(
                    Question::Host {
                        ask: Box::new(ask),
                        reply,
                    },
                    acting,
                    window,
                    cx,
                );
            }
            Ask::Pick { .. }
            | Ask::Input { .. }
            | Ask::ChooseFiles { .. }
            | Ask::ChooseNewFile { .. } => {
                self.extension_question(
                    Question::Host {
                        ask: Box::new(ask),
                        reply,
                    },
                    acting,
                    window,
                    cx,
                );
            }
            Ask::OpenLink { ref uri, .. } => {
                // `vscode.open` is also how extensions open files.
                if let Some(path) = uri::to_path(uri) {
                    return self.open_for_extension(path, None, access, acting, &reply, window, cx);
                }
                match link(uri) {
                    Some(_) => self.extension_question(
                        Question::Host {
                            ask: Box::new(ask),
                            reply,
                        },
                        acting,
                        window,
                        cx,
                    ),
                    None => reply.refuse("Knurl opens web and mail links only"),
                }
            }
            Ask::Open { uri, selection } => match uri::to_path(&uri) {
                Some(path) => {
                    self.open_for_extension(path, selection, access, acting, &reply, window, cx)
                }
                None => reply.refuse("Knurl lets extensions open files on the disk only"),
            },
            Ask::Select {
                uri,
                version,
                selections,
            } => {
                let Some(editor) = self.told_editor(&uri, Some(version), cx) else {
                    return;
                };
                editor.update(cx, |editor, cx| {
                    let rope = editor.rope().clone();
                    let at = |place| from_lsp(&rope, position(place), Encoding::Utf16);
                    let ranges: Vec<_> = (selections.iter())
                        .map(|[a, b, c, d]| at([*a, *b])..at([*c, *d]))
                        .collect();
                    editor.select_ranges(&ranges, 0, window, cx);
                });
            }
            Ask::Reveal { uri, line, how } => {
                if let Some(editor) = self.told_editor(&uri, None, cx) {
                    // `AtTop` of VS Code's `TextEditorRevealType`.
                    editor.update(cx, |editor, cx| editor.reveal_line(line, how == 3, cx));
                }
            }
            Ask::Snippet {
                uri,
                version,
                ranges,
                text,
            } => {
                let done = self
                    .told_editor(&uri, Some(version), cx)
                    .is_some_and(|editor| {
                        editor.update(cx, |editor, cx| {
                            let rope = editor.rope().clone();
                            let mut ranges: Vec<_> = (ranges.iter())
                                .map(|range| range_from_lsp(&rope, *range, Encoding::Utf16))
                                .collect();
                            ranges.sort_by_key(|range| range.start);
                            let version = editor.version();
                            editor.insert_snippet(&text, &ranges, version, window, cx)
                        })
                    });
                reply.answer(json!(done));
            }
            // Saving writes the user's unsaved text to disk: only when the user is acting
            // in this extension, never out of the blue.
            Ask::Command { command } if writes_files(&command) && !trusted_now => {
                reply.refuse("saving needs the user to act in the extension, or full access")
            }
            Ask::Command { command } => {
                let action = (may_run(&command)).then(|| crate::menus::build_action(&command, cx));
                match action.flatten() {
                    Some(action) => window.dispatch_action(action, cx),
                    None => reply.refuse(&format!(
                        "the command {} is not one extensions can use in Knurl",
                        one_line(&command, 100)
                    )),
                }
            }
            Ask::ShowView { view } => {
                let views = self.extension_views.0.clone();
                // Out of the blue it would take the user's place away.
                if acting && views.update(cx, |views, cx| views.open_view(&view, cx)) {
                    self.show_view(SidebarView::ExtensionViews, window, cx);
                }
            }
            // What a terminal runs, it runs for the user, without limits: the host with limits
            // doesn't ask for these. A pseudoterminal runs nothing (ADR-046).
            Ask::Terminal { pty: false, .. } | Ask::TerminalText { .. } if !full => {
                reply.refuse("terminals that run programs need full access")
            }
            Ask::Terminal {
                pty: true,
                extension,
                name,
                show,
                ..
            } => {
                // As a later `show()`: out of the blue only for full access, and the
                // keyboard only while the user waits on the extension.
                let show = show.filter(|_| full || acting).map(|s| s.focus && acting);
                let known = extension.and_then(|id| {
                    let store = Extensions::global(cx)?;
                    let programs = store.read(cx).programs();
                    Some(programs.running(&id)?.name.clone())
                });
                match known {
                    Some(extension) => {
                        let asked = PseudoAsked {
                            extension,
                            name,
                            show,
                        };
                        self.open_pseudo_terminal(host, asked, reply, window, cx)
                    }
                    None => reply.refuse("there is no such extension"),
                }
            }
            Ask::Terminal {
                name,
                program,
                arguments,
                folder,
                env,
                show,
                ..
            } => {
                let show = show.filter(|_| full || acting).map(|s| s.focus && acting);
                let wanted = Wanted {
                    name: one_line(&name, 60).into(),
                    program,
                    arguments,
                    folder,
                    env,
                };
                self.open_extension_terminal(host, wanted, show, reply, window, cx);
            }
            Ask::TerminalText { id, text } => self.type_in_extension_terminal(host, id, &text, cx),
            // Out of the blue, one with limits doesn't bring the panel up.
            Ask::TerminalShow { id, focus } => {
                if full || acting {
                    self.show_extension_terminal(host, id, focus && acting, window, cx)
                }
            }
            Ask::TerminalClose { id } => self.close_extension_terminal(host, id, window, cx),
            Ask::TerminalWrite { id, data } => {
                self.write_pseudo_terminal(host, id, data, reply, cx)
            }
            Ask::TerminalEnd { id, code } => self.end_pseudo_terminal(host, id, code, cx),
            Ask::TerminalName { id, name } => self.rename_pseudo_terminal(host, id, &name, cx),
            Ask::TerminalSize { id, cols, rows } => {
                self.size_pseudo_terminal(host, id, cols, rows, cx)
            }
            // Asked first unless the user waits for an extension with full access.
            Ask::ExecuteTask {
                extension,
                execution,
                task,
            } => {
                let asked = super::extension_tasks::Asked {
                    host,
                    access,
                    acting,
                    extension,
                    execution,
                };
                self.execute_extension_task(asked, &task, reply, window, cx)
            }
            Ask::TerminateTask { execution } => self.terminate_extension_task(host, &execution, cx),
            Ask::Copy { text } => match trusted_now {
                true => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                false => reply.refuse("it may copy only while it runs a command of yours"),
            },
            Ask::Save { uri } => {
                let editor = uri::to_path(&uri)
                    .filter(|path| trusted_now && !self.elsewhere(path, cx))
                    .and_then(|path| self.editor_of_open_file(&path, cx));
                let saved = editor.map(|editor| editor.update(cx, |e, cx| !e.save_if_dirty(cx)));
                reply.answer(json!(saved == Some(true)));
            }
            Ask::SaveCustom { tab, data } => self.save_custom_for(host, tab, data, reply, cx),
            Ask::SaveAll => reply.answer(json!(trusted_now && self.save_before_task(cx))),
            Ask::Secret {
                extension,
                op,
                key,
                value,
            } => {
                let work = cx.background_spawn(async move {
                    use crate::extension_secrets as secrets;
                    let folder = extensions::folder()
                        .ok_or_else(|| anyhow::anyhow!("there is no configuration folder"))?;
                    match (op.as_str(), value) {
                        ("get", _) => secrets::get(&folder, &extension, access, &key),
                        ("set", Some(value)) => {
                            secrets::set(&folder, &extension, access, &key, Some(&value))?;
                            Ok(None)
                        }
                        ("delete", _) => {
                            secrets::set(&folder, &extension, access, &key, None)?;
                            Ok(None)
                        }
                        _ => anyhow::bail!("this is not a request about a secret"),
                    }
                });
                cx.spawn(async move |_, _| match work.await {
                    Ok(value) => reply.answer(json!(value)),
                    Err(err) => reply.refuse(&format!("{err:#}")),
                })
                .detach();
            }
            Ask::Configure {
                extension,
                key,
                value,
            } => self.configure_extension(&extension, key, value, access, reply, window, cx),
            Ask::StartDebugging { .. }
            | Ask::StopDebugging { .. }
            | Ask::DebugRequest { .. }
            | Ask::ChangeBreakpoints { .. } => {
                self.extension_debug_asks(ask, access, acting, reply, window, cx)
            }
        }
    }

    /// The editor of the open file `path`: the view in front if it shows it. Extensions send
    /// the paths of open files as they were told them, so the disk is asked only when that is
    /// not one of them (another spelling of an open file's path).
    fn editor_of_open_file(&self, path: &Path, cx: &App) -> Option<Entity<Editor>> {
        let find = |path: &Path| {
            let front = (self.active_editor(cx))
                .filter(|editor| editor.read(cx).doc(cx).path.as_deref() == Some(path));
            front.or_else(|| self.editor_for_path(path, cx))
        };
        find(path).or_else(|| find(&text::normalize_path(path)))
    }

    /// The editor of the open file `uri`, if its text is the one the extension knows.
    fn told_editor(
        &self,
        uri: &str,
        version: Option<i32>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Editor>> {
        let path = uri::to_path(uri).filter(|path| !self.elsewhere(path, cx))?;
        let servers = LanguageServers::global(cx)?;
        let editor = self.editor_of_open_file(&path, cx)?;
        let buffer = editor.read(cx).buffer().clone();
        let current = servers.update(cx, |servers, cx| {
            servers.flush(&buffer, cx);
            servers.server_version(buffer.entity_id())
        })?;
        version.is_none_or(|v| v == current).then_some(editor)
    }

    /// Whether an extension's `path` is on another computer, outside the open folder. Such
    /// a path is not looked at: on Windows that alone offers the user's sign-in to it,
    /// and can hold the editor up while it waits.
    fn elsewhere(&self, path: &Path, cx: &App) -> bool {
        fileops::is_other_computer(path, self.root(cx).as_deref())
    }

    #[expect(clippy::too_many_arguments)]
    fn open_for_extension(
        &mut self,
        path: PathBuf,
        selection: Option<[u32; 4]>,
        access: Access,
        acting: bool,
        reply: &Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.elsewhere(&path, cx) {
            return reply.refuse("Knurl opens files on this computer only");
        }
        let path = text::normalize_path(&path);
        let inside = (self.root(cx)).is_some_and(|root| path.starts_with(root));
        if access == Access::Limited && !(acting && inside) {
            return reply.refuse("it may open files of this folder, for a command of yours");
        }
        let reply = reply.clone();
        self.open_path_then(&path, window, cx, move |this, window, cx| {
            if let (Some([a, b, c, d]), Some(editor)) = (selection, this.active_editor(cx)) {
                editor.update(cx, |editor, cx| {
                    let range = Range::new(position([a, b]), position([c, d]));
                    let range = range_from_lsp(editor.rope(), range, Encoding::Utf16);
                    editor.select_range(range, window, cx);
                });
            }
            reply.answer(Value::Null);
        });
    }

    #[expect(clippy::too_many_arguments)]
    fn configure_extension(
        &mut self,
        extension: &str,
        key: String,
        value: Value,
        access: Access,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let declared = Extensions::global(cx).is_some_and(|store| {
            let program = store.read(cx).programs().get(extension);
            program.is_some_and(|p| p.program.settings.contains(&key))
        });
        if !declared {
            return reply.refuse("an extension can change the settings it declares, and no others");
        }
        if !may_configure(&key, access) {
            return reply.refuse("this setting is for you to change, in settings.json");
        }
        // settings.json is read at every start and on every change: one value must not
        // fill it.
        if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > MAX_SETTING_BYTES) {
            return reply.refuse("the value is larger than settings take (256 KB)");
        }
        let update = cx.background_spawn(async move {
            Settings::update(|settings| {
                match value {
                    Value::Null => settings.other.remove(&key),
                    value => settings.other.insert(key, value),
                };
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            match update.await {
                Ok(()) => reply.answer(Value::Null),
                Err(err) => reply.refuse(&format!("{err:#}")),
            }
            this.update_in(cx, |this, window, cx| this.reload_settings(window, cx))
                .ok();
        })
        .detach();
    }
}

/// Largest value an extension may give one of its settings, as JSON.
const MAX_SETTING_BYTES: usize = 256 * 1024;

/// Longest arguments of a `command:` link, once decoded, and most of them.
const MAX_LINK_ARGUMENTS: usize = 64 * 1024;
const MAX_LINK_ARGUMENT_COUNT: usize = 32;

/// The arguments after `?` in a `command:` link: JSON, escaped as in an address. An array
/// is the list of them; anything else is one. Written by a page or an extension: untrusted.
fn link_arguments(text: &str) -> Result<Vec<Value>, &'static str> {
    const BAD: &str = "The link's arguments can't be read: it was not run.";
    if text.is_empty() {
        return Ok(Vec::new());
    }
    if text.len() > 3 * MAX_LINK_ARGUMENTS {
        return Err(BAD);
    }
    let bytes = uri::decode(text).ok_or(BAD)?;
    if bytes.len() > MAX_LINK_ARGUMENTS {
        return Err(BAD);
    }
    match serde_json::from_slice(&bytes).map_err(|_| BAD)? {
        Value::Array(all) if all.len() > MAX_LINK_ARGUMENT_COUNT => Err(BAD),
        Value::Array(all) => Ok(all),
        one => Ok(vec![one]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_of_links_are_read() {
        assert_eq!(link_arguments(""), Ok(vec![]));
        assert_eq!(
            link_arguments("%5B%22a%22%2C1%5D"),
            Ok(vec![json!("a"), json!(1)])
        );
        assert_eq!(
            link_arguments(r#"["a",{"b":2}]"#),
            Ok(vec![json!("a"), json!({ "b": 2 })])
        );
        assert_eq!(link_arguments("%22one%22"), Ok(vec![json!("one")]));
        let many = format!("[{}]", vec!["1"; MAX_LINK_ARGUMENT_COUNT + 1].join(","));
        for bad in [
            "%ZZ",
            "[1,",
            "%FF",
            many.as_str(),
            &format!("\"{}\"", "x".repeat(MAX_LINK_ARGUMENTS)),
        ] {
            assert!(link_arguments(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn extensions_run_only_harmless_commands() {
        for command in [
            "editor.action.formatDocument",
            "undo",
            "cursorDown",
            "workbench.view.scm",
        ] {
            assert!(may_run(command), "{command}");
        }
        for command in [
            "editor.action.clipboardPasteAction",
            "workbench.action.terminal.new",
            "workbench.trust.manage",
            "undoAll",
            "workbench.action.tasks.runTask",
            "workbench.action.debug.start",
        ] {
            assert!(!may_run(command), "{command}");
        }
    }

    #[test]
    fn settings_that_start_programs_are_not_for_limited_extensions() {
        for key in [
            "rust-analyzer.check.overrideCommand",
            "python.defaultInterpreterPath",
            "languageServers.tsgo.command",
            "terminal.integrated.shell.windows",
            "[rust].x",
            "Prettier.prettierPath",
            // Names the program Run Code starts, and where (review finding).
            "runCode.executorMap",
            "runCode.cwd",
        ] {
            assert!(!may_configure(key, Access::Limited), "{key}");
            assert!(may_configure(key, Access::Full), "{key}");
        }
        assert!(may_configure("todo-tree.general.tags", Access::Limited));
        for key in [
            "extensions.fullAccess",
            "agent.servers",
            "Extensions.runPrograms",
        ] {
            assert!(!may_configure(key, Access::Full), "{key}");
        }
    }

    #[test]
    fn only_web_and_mail_links_open() {
        assert!(link("https://example.com/a?b=c").is_some());
        assert!(link("mailto:a@b.c").is_some());
        for bad in [
            "file:///c:/x.exe",
            "ms-settings:x",
            "javascript:1",
            "C:\\x.exe",
            "x",
        ] {
            assert!(link(bad).is_none(), "{bad}");
        }
        assert!(link(&format!("https://a.b/{}", "x".repeat(MAX_LINK))).is_none());
    }
}
