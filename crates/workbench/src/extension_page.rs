//! What there is to know about one extension or plugin, in a tab: what it brings, what it
//! may do, what of it does not work here, and the choices that go with that.
//!
//! What it does goes through the Extensions view, so both always say the same.

use std::sync::Arc;

use extensions::Access;
use extensions::open_vsx::Found;
use gpui::{
    App, ClickEvent, Context, Div, ElementId, Entity, FocusHandle, Focusable, RenderImage,
    ScrollHandle, SharedString, Stateful, Subscription, Window, div, prelude::*,
};
use plugins::Plugin;
use ui::theme::{self, scaled};

use crate::agent_panel::render::button;
use crate::extension_pictures::PictureOf;
use crate::extensions::Installed;
use crate::extensions_view::{
    ExtensionsView, ExtensionsViewEvent, Subject, WHAT_WORKS, access_change, described, link,
    muted, plugin_key, portrait, thousands,
};
use crate::language_servers::LanguageServers;

pub(crate) struct ExtensionPage {
    view: Entity<ExtensionsView>,
    subject: Subject,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    _changed: Vec<Subscription>,
}

/// What stands at the top of a page.
struct Head {
    picture: Option<Arc<RenderImage>>,
    name: SharedString,
    facts: Vec<SharedString>,
    about: SharedString,
    actions: Div,
}

impl Focusable for ExtensionPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ExtensionPage {
    pub fn new(view: Entity<ExtensionsView>, subject: Subject, cx: &mut Context<Self>) -> Self {
        let (store, pictures) = {
            let view = view.read(cx);
            (view.store().clone(), view.pictures().clone())
        };
        let mut changed = vec![
            cx.observe(&view, |_, _, cx| cx.notify()),
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&pictures, |_, _, cx| cx.notify()),
        ];
        if let Some(servers) = LanguageServers::global(cx) {
            changed.push(cx.observe(&servers, |_, _, cx| cx.notify()));
        }
        Self {
            view,
            subject,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _changed: changed,
        }
    }

    pub fn show(&mut self, subject: Subject, cx: &mut Context<Self>) {
        if self.subject != subject {
            self.subject = subject;
            self.scroll = ScrollHandle::new();
            cx.notify();
        }
    }

    pub fn title(&self) -> String {
        match &self.subject {
            Subject::Extension { name, .. } => format!("Extension: {name}"),
            Subject::Plugin { name, .. } => format!("Plugin: {name}"),
        }
    }

    fn render_extension(
        &self,
        id: &str,
        name: &SharedString,
        found: Option<&Found>,
        cx: &mut Context<Self>,
    ) -> Div {
        let store = self.view.read(cx).store().read(cx).installed();
        let installed = store.iter().find(|e| e.id == id);
        let of = match (installed, found.and_then(|f| f.picture.clone())) {
            // The registry's is there even for one installed before pictures were kept.
            (_, Some(url)) => Some(PictureOf::Found(url)),
            (Some(_), None) => Some(PictureOf::Installed(id.to_owned())),
            (None, None) => None,
        };
        let pictures = self.view.read(cx).pictures().clone();
        let picture = of.and_then(|of| pictures.update(cx, |p, cx| p.get(&of, cx)));

        let mut facts: Vec<SharedString> = Vec::new();
        match (installed, found) {
            (Some(e), _) => {
                facts.extend([e.publisher.clone(), e.version.clone(), e.license.clone()])
            }
            (None, Some(f)) => facts.extend([f.publisher.clone().into(), f.version.clone().into()]),
            (None, None) => {}
        }
        if let Some(found) = found {
            facts.push(format!("{} downloads", thousands(found.downloads)).into());
        }
        let about = match (installed, found) {
            (Some(e), _) => e.description.clone(),
            (None, Some(f)) => f.description.clone().into(),
            (None, None) => "It is not installed any more.".into(),
        };
        let head = Head {
            picture,
            name: name.clone(),
            facts,
            about,
            actions: self.extension_actions(id, installed, found, cx),
        };
        let page = div().flex().flex_col().child(self.header(head, id, cx));
        match (installed, found) {
            (Some(extension), _) => self.what_it_brings(page, extension, cx),
            (None, Some(_)) => self.what_to_expect(page, id, cx),
            (None, None) => page,
        }
    }

    fn header(
        &self,
        Head {
            picture,
            name,
            facts,
            about,
            actions,
        }: Head,
        key: &str,
        cx: &App,
    ) -> Div {
        let facts = facts
            .into_iter()
            .filter(|fact| !fact.is_empty())
            .enumerate();
        let facts = facts.flat_map(|(i, fact)| {
            let bar = (i > 0).then(|| div().w(scaled(1.)).h(scaled(12.)).bg(theme::border()));
            [bar, Some(div().child(fact))].into_iter().flatten()
        });
        div()
            .pb_5()
            .flex()
            .gap_5()
            .border_b_1()
            .border_color(theme::border())
            .child(portrait(picture, 96.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(scaled(24.))
                            .line_height(scaled(30.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_3()
                            .text_color(theme::muted_foreground())
                            .children(facts),
                    )
                    .child(div().child(described(about)))
                    .child(actions)
                    .children(
                        self.view
                            .read(cx)
                            .outcome_of(key)
                            .map(|words| div().child(words)),
                    ),
            )
    }

    fn extension_actions(
        &self,
        id: &str,
        installed: Option<&Installed>,
        found: Option<&Found>,
        cx: &mut Context<Self>,
    ) -> Div {
        let actions = div().pt_1().flex().flex_wrap().items_center().gap_2();
        let actions =
            if self.view.read(cx).is_busy(id) {
                actions.child(muted("Working…"))
            } else if installed.is_some() {
                let id = id.to_owned();
                actions.child(
                    button("extension-page-remove", "Uninstall", false).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.view
                                .update(cx, |view, cx| view.uninstall(id.clone(), cx))
                        },
                    )),
                )
            } else if id == extensions::CLAUDE_CODE {
                actions.child(
                    button("extension-page-agents", "Open Agent Panel", true).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            (this.view).update(cx, |_, cx| cx.emit(ExtensionsViewEvent::ShowAgents))
                        }),
                    ),
                )
            } else if let Some(found) = found.filter(|_| extensions::built_in(id).is_none()) {
                let found = found.clone();
                actions.child(button("extension-page-install", "Install", true).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.view
                            .update(cx, |view, cx| view.install_found(&found, cx))
                    }),
                ))
            } else {
                actions
            };
        actions.children(found.and_then(Found::page).map(|url| {
            link("extension-page-web", "Open Its Page on Open VSX")
                .on_click(move |_, _, cx| cx.open_url(url.as_str()))
        }))
    }

    /// Before it is installed: what of it can work, and what it could do.
    fn what_to_expect(&self, page: Div, id: &str, cx: &App) -> Div {
        if let Some(words) = extensions::built_in(id) {
            let title = match id == extensions::CLAUDE_CODE {
                true => "Where It Is",
                false => "Not Needed",
            };
            return page.child(section(title).child(format!("{}.", sentence(words))));
        }
        let store = self.view.read(cx).store().read(cx);
        let programs = match store.programs().on() {
            true => {
                "If it is a program, it runs with limits: it can read the folder you have open \
                 and writes only its own data. Should it need more, it says so here, and you \
                 decide."
            }
            false => {
                "Programs of extensions are off. If this one is a program, it can't be \
                 installed before you turn them on in the menu of the Extensions view."
            }
        };
        page.child(
            section("What Works Here")
                .children(
                    extensions::server_recipe(id).map(|recipe| {
                        format!("Its language server for {} works here.", recipe.files)
                    }),
                )
                .child(WHAT_WORKS)
                .child(programs)
                .child(muted(
                    "Once it is installed, this page lists what it brings and what of it does \
                     not work.",
                )),
        )
    }

    fn what_it_brings(&self, page: Div, extension: &Installed, cx: &mut Context<Self>) -> Div {
        let active = theme::active();
        let themes = extension.themes.iter().enumerate().map(|(i, name)| {
            let pick = name.clone();
            chip("extension-theme", i, name.clone(), **name == *active.name).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    let chosen = ExtensionsViewEvent::UseTheme(pick.clone());
                    this.view.update(cx, |_, cx| cx.emit(chosen));
                },
            ))
        });
        let themes: Vec<_> = themes.collect();
        let used = ui::icon_pack().map(|pack| pack.name.clone());
        let icons = extension.icon_themes.iter().enumerate().map(|(i, name)| {
            let chosen = used.as_ref() == Some(name);
            // A second click goes back to our own icons.
            let pick = (!chosen).then(|| name.clone());
            chip("extension-icons", i, name.clone(), chosen).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    let chosen = ExtensionsViewEvent::UseIcons(pick.clone());
                    this.view.update(cx, |_, cx| cx.emit(chosen));
                },
            ))
        });
        let icons: Vec<_> = icons.collect();
        let chips = || div().flex().flex_wrap().gap_2();
        page.when(extension.program, |d| d.child(self.program(extension, cx)))
            .when(!themes.is_empty(), |d| {
                d.child(
                    section("Color Themes")
                        .child(muted("Click one to use it."))
                        .child(chips().children(themes)),
                )
            })
            .when(!icons.is_empty(), |d| {
                d.child(
                    section("File Icons")
                        .child(muted("Click to use them, again to stop."))
                        .child(chips().children(icons)),
                )
            })
            .when(extension.snippets > 0, |d| {
                d.child(section("Snippets").child(match extension.snippets {
                    1 => "1 snippet, offered as you type.".to_string(),
                    n => format!("{n} snippets, offered as you type."),
                }))
            })
            .when_some(extension.server, |d, recipe| {
                let words = server_words(recipe);
                d.child(
                    section("Language Server")
                        .child(words)
                        .children(recipe.network.map(|words| format!("{words}."))),
                )
            })
            .when(!extension.left_out.is_empty(), |d| {
                d.child(
                    section("What Does Not Work Here")
                        .children(extension.left_out.iter().map(|words| item(words.clone()))),
                )
            })
    }

    /// What the program of an extension may do, and what it could not do so far.
    fn program(&self, extension: &Installed, cx: &mut Context<Self>) -> Div {
        let part = section("Program and Access");
        let programs = self.view.read(cx).store().read(cx).programs();
        let Some(program) = programs.get(&extension.id) else {
            return part;
        };
        if !programs.on() {
            return part.child(
                "Its program does not run: \"Run Programs of Extensions\" is off. It is in the \
                 menu of the Extensions view.",
            );
        }
        let words = match program.access {
            Access::Limited => {
                "Its program runs with limits: it reads this folder and writes only its own data."
            }
            Access::Full => {
                "Its program has full access: it can do everything your own programs can."
            }
        };
        let commands = match program.program.commands.len() {
            0 => None,
            1 => Some("Its command is in the command palette.".to_string()),
            n => Some(format!("Its {n} commands are in the command palette.")),
        };
        let (action, next) = access_change(program.access);
        let notes = LanguageServers::global(cx)
            .map(|servers| servers.read(cx).host_notes(&extension.id).to_vec())
            .unwrap_or_default();
        let (id, name) = (extension.id.clone(), extension.name.clone());
        let change = button("extension-page-access", action, false).on_click(cx.listener(
            move |this, _: &ClickEvent, window, cx| {
                let (id, name) = (id.clone(), name.clone());
                (this.view).update(cx, |view, cx| view.give_access(id, name, next, window, cx))
            },
        ));
        part.child(words)
            .children(commands)
            .when(!notes.is_empty(), |d| {
                d.child(muted("So far, this did not work:"))
                    .children(notes.into_iter().map(item))
            })
            .child(div().flex().child(change))
    }

    fn render_plugin(&self, id: &str, name: &SharedString, cx: &mut Context<Self>) -> Div {
        let plugins = self.view.read(cx).store().read(cx).plugins();
        let plugin: Option<&Plugin> = plugins.iter().find(|p| p.manifest.id == id);
        let key = plugin_key(id);
        let actions = div().pt_1().flex().items_center().gap_2();
        let actions = if self.view.read(cx).is_busy(&key) {
            actions.child(muted("Working…"))
        } else if plugin.is_some() {
            let id = id.to_owned();
            actions.child(
                button("extension-page-remove", "Uninstall", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.view
                            .update(cx, |view, cx| view.remove_plugin(id.clone(), cx))
                    },
                )),
            )
        } else {
            actions
        };
        let (facts, about) = match plugin {
            Some(p) => (
                vec!["Plugin".into(), p.manifest.version.clone().into()],
                p.manifest.description.clone().into(),
            ),
            None => (Vec::new(), "It is not installed any more.".into()),
        };
        let head = Head {
            picture: None,
            name: name.clone(),
            facts,
            about,
            actions,
        };
        div()
            .flex()
            .flex_col()
            .child(self.header(head, &key, cx))
            .when_some(plugin, |d, plugin| {
                let brings = crate::plugins::brings(&plugin.manifest);
                d.when(!brings.is_empty(), |d| {
                    d.child(section("What It Brings").children(brings))
                })
                .child(section("What It May Do").child(crate::plugins::may(&plugin.manifest)))
            })
    }
}

fn server_words(recipe: &extensions::ServerRecipe) -> String {
    let mut words = format!(
        "Language server for {files} files. It starts with the first one you open in a folder \
         you trust",
        files = recipe.files
    );
    words.push_str(match recipe.project_code {
        true => ", if the project uses it,",
        false => "",
    });
    words.push_str(
        " and stops 10 minutes after the last one is closed. Its memory is in the Processes view.",
    );
    words.push_str(match recipe.python {
        true => " It can read the project and Python's libraries,",
        false => " It can read the project,",
    });
    words.push_str(" but not write files or start programs.");
    if recipe.project_code {
        words.push_str(
            " It runs the project's own settings and plugins, which can bring machine code that \
             these limits do not hold.",
        );
    }
    words
}

/// `words` with a large first letter.
fn sentence(words: &str) -> String {
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn section(title: &'static str) -> Div {
    div().pt_5().flex().flex_col().gap_2().child(
        div()
            .text_size(scaled(15.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(title),
    )
}

/// One of several things, with a dot before it.
fn item(words: SharedString) -> Div {
    div()
        .flex()
        .gap_2()
        .child(
            div()
                .flex_none()
                .text_color(theme::muted_foreground())
                .child("•"),
        )
        .child(div().flex_1().min_w_0().child(words))
}

/// One of the themes of an extension, to click.
fn chip(group: &'static str, index: usize, name: SharedString, chosen: bool) -> Stateful<Div> {
    div()
        .id(ElementId::NamedInteger(group.into(), index as u64))
        .px_2()
        .py_0p5()
        .rounded_sm()
        .border_1()
        .border_color(match chosen {
            true => theme::focus_border(),
            false => theme::border(),
        })
        .cursor_pointer()
        .hover(|d| d.bg(theme::list_hover()))
        .child(name)
}

impl Render for ExtensionPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match self.subject.clone() {
            Subject::Extension { id, name, found } => {
                self.render_extension(&id, &name, found.as_deref(), cx)
            }
            Subject::Plugin { id, name } => self.render_plugin(&id, &name, cx),
        };
        div()
            .id("extension-page")
            .track_focus(&self.focus_handle)
            .track_scroll(&self.scroll)
            .size_full()
            .overflow_y_scroll()
            .bg(theme::background())
            .text_size(scaled(13.))
            .line_height(scaled(20.))
            .child(
                div()
                    .w_full()
                    .max_w(scaled(860.))
                    .mx_auto()
                    .px_8()
                    .py_6()
                    .child(page),
            )
    }
}
