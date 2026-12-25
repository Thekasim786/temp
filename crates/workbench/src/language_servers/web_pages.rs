//! Web pages of extensions, as their hosts speak of them. The workspace shows them.

use std::path::PathBuf;

use extensions::Access;
use gpui::{AppContext as _, Context, Task};
use pages::limits;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{LanguageServers, Program, ServerState};

/// Most folders a web page may show files of.
const MAX_ROOTS: usize = 100;
/// Most kinds of pages that can be brought back after a restart, over all extensions.
const MAX_SERIALIZERS: usize = 256;
/// Longest name of a kind of page.
const MAX_VIEW_TYPE: usize = 256;

/// A web page of an extension: the host it belongs to, and its number there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageKey {
    pub server: u64,
    pub page: u64,
}

/// What an extension does with a page. Texts are as it wrote them: not trusted.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "do", rename_all = "camelCase")]
pub enum PageAsk {
    /// A new one: a tab, or what is in `view`.
    Open {
        extension: String,
        #[serde(default)]
        view: Option<String>,
        title: String,
        /// The extension's name for this kind of page.
        #[serde(default, rename = "viewType")]
        view_type: Option<String>,
        #[serde(default)]
        beside: bool,
        #[serde(default)]
        focus: bool,
        /// It goes on while it is out of sight.
        #[serde(default)]
        retain: bool,
        /// A page of the last session that its extension brought back: the editor's
        /// number for the tab it goes into.
        #[serde(default)]
        revive: Option<u64>,
        /// The extension's editor of a file: the editor's number for the file's tab.
        #[serde(default)]
        custom: Option<u64>,
    },
    Load {
        html: String,
        scripts: bool,
        /// Its links may run commands.
        commands: bool,
        roots: Vec<PathBuf>,
    },
    Title {
        title: String,
    },
    /// A message, as JSON.
    Post {
        json: String,
    },
    Show {
        focus: bool,
    },
    Close,
    /// More than a page may have: it is ended, with these words. Never from the extension.
    #[serde(skip)]
    TooMuch {
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum PageEvent {
    Asked {
        key: PageKey,
        access: Access,
        /// Something the user started.
        acting: bool,
        ask: PageAsk,
    },
    /// The host of these pages stopped.
    Gone { server: u64 },
    /// An extension's document in the editor's tab `tab` has unsaved changes, or no longer
    /// has. Its extension may not have that tab: that is for the workspace to see.
    CustomDirty { server: u64, tab: u64, dirty: bool },
}

/// What an extension's editor of a kind shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomKind {
    /// Text the editor keeps: its document, which the extension changes with edits.
    Text,
    /// A document of the extension's own, which it saves, reverts and undoes itself.
    Document,
}

/// What the user does with an extension's document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomDo {
    Save,
    Undo,
    Redo,
}

impl CustomDo {
    fn word(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Undo => "undo",
            Self::Redo => "redo",
        }
    }
}

impl gpui::EventEmitter<PageEvent> for LanguageServers {}

fn read(mut params: Value) -> Option<(u64, PageAsk)> {
    let page = params.as_object_mut()?.remove("page")?.as_u64()?;
    let ask = serde_json::from_value(params).ok()?;
    let why = match &ask {
        PageAsk::Load { html, .. } if html.len() > limits::HTML => {
            "its extension gave it more text than a page may have (32 MB)"
        }
        PageAsk::Load { roots, .. } if roots.len() > MAX_ROOTS => {
            "its extension named more folders for it than a page may show files of"
        }
        PageAsk::Post { json } if json.len() > limits::MESSAGE => {
            "its extension sent it a message larger than Knurl takes (16 MB)"
        }
        _ => return Some((page, ask)),
    };
    let why = format!("The page was closed: {why}.");
    Some((page, PageAsk::TooMuch { why }))
}

impl LanguageServers {
    /// Host `id` does something with a page.
    pub(super) fn page_asked(&mut self, id: u64, params: Value, cx: &mut Context<Self>) {
        let Some((page, ask)) = read(params) else {
            return;
        };
        let Some(server) = self.server(id) else {
            return;
        };
        let Program::Host(program) = &server.program else {
            return;
        };
        if let PageAsk::Open { extension, .. } = &ask
            && !program.has(extension)
        {
            return;
        }
        cx.emit(PageEvent::Asked {
            key: PageKey { server: id, page },
            access: program.access,
            acting: server.acting.now(),
            ask,
        });
    }

    /// A message of a page, as JSON. `by_user`: the user has just clicked or typed there, so
    /// its extension may do and ask what it may not out of the blue.
    pub fn page_said(&mut self, key: PageKey, json: &str, by_user: bool, cx: &mut Context<Self>) {
        const SAID: &str = "knurl/pageSaid";
        let params = json!({ "page": key.page, "json": json });
        if !by_user {
            return self.tell_host(key.server, SAID, params);
        }
        let done: Task<_> = self.ask_host(key.server, SAID, params, true, cx);
        // The host says itself what goes wrong. Dropped, it would be cancelled.
        cx.background_spawn(async move {
            let _ = done.await;
        })
        .detach();
    }

    /// Whether the user sees a page, and works in it.
    pub fn page_seen(&self, key: PageKey, visible: bool, active: bool) {
        let params =
            json!({ "page": key.page, "what": "seen", "visible": visible, "active": active });
        self.tell_host(key.server, "knurl/pageDid", params);
    }

    /// An extension can bring its pages of a kind back after a restart, or no longer can.
    pub(super) fn page_serializer(&mut self, id: u64, params: &Value) {
        let (Some(extension), Some(view_type)) =
            (params["extension"].as_str(), params["viewType"].as_str())
        else {
            return;
        };
        let Some(Program::Host(program)) = self.server(id).map(|server| &server.program) else {
            return;
        };
        if !program.has(extension) || view_type.is_empty() || view_type.len() > MAX_VIEW_TYPE {
            return;
        }
        let key = (extension.to_owned(), view_type.to_owned());
        let serializers = &mut self.hosts.serializers;
        if params["gone"].as_bool() == Some(true) {
            serializers.remove(&key);
        } else if serializers.len() < MAX_SERIALIZERS {
            serializers.insert(key);
        }
    }

    /// Whether `extension` can bring back its pages of `view_type` after a restart.
    pub fn revives(&self, extension: &str, view_type: &str) -> bool {
        // Without allocating: this is asked for each page whenever the session is kept.
        (self.hosts.serializers.iter()).any(|(e, v)| e == extension && v == view_type)
    }

    /// Asks the extension to bring back a page of the last session, into the tab the editor
    /// numbered `tab`. The answer says whether it did; the page itself comes as any other.
    pub fn revive_page(
        &mut self,
        extension: &str,
        page: &::session::Page,
        tab: u64,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool, String>> {
        let params = json!({
            "extension": extension,
            "viewType": page.view_type,
            "title": page.title,
            "state": page.state,
            "revive": tab,
        });
        let asked = match self.host_of(extension, cx) {
            Ok(id) => self.ask_host(id, "knurl/revivePage", params, false, cx),
            Err(why) => return Task::ready(Err(why.into())),
        };
        cx.background_spawn(async move {
            let answer = asked.await?;
            Ok(answer["revived"].as_bool() == Some(true))
        })
    }

    /// What `extension`'s editor of `view_type` shows; `None` if it has no such editor.
    /// Starts the extension.
    pub fn custom_editor_kind(
        &mut self,
        extension: &str,
        view_type: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<CustomKind>, String>> {
        let params = json!({ "extension": extension, "viewType": view_type });
        let asked = match self.host_of(extension, cx) {
            Ok(id) => self.ask_host(id, "knurl/customEditor", params, false, cx),
            Err(why) => return Task::ready(Err(why.into())),
        };
        cx.background_spawn(async move {
            Ok(match asked.await?["kind"].as_str() {
                Some("text") => Some(CustomKind::Text),
                Some("document") => Some(CustomKind::Document),
                _ => None,
            })
        })
    }

    /// Asks `extension` to open the file at `path` in its editor of `view_type`, in the
    /// editor's tab `tab`: the user opened it. Its page comes as any other; the answer says
    /// whether the extension tells when its document changes (when it is one of its own).
    pub fn open_custom_editor(
        &mut self,
        extension: &str,
        view_type: &str,
        path: &std::path::Path,
        tab: u64,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool, String>> {
        let params = json!({
            "extension": extension, "viewType": view_type, "path": path, "tab": tab,
        });
        let asked = match self.host_of(extension, cx) {
            Ok(id) => self.ask_host(id, "knurl/openCustomEditor", params, true, cx),
            Err(why) => return Task::ready(Err(why.into())),
        };
        cx.background_spawn(async move {
            let answer = asked.await?;
            match answer["opened"].as_bool() {
                Some(true) => Ok(answer["editable"].as_bool() == Some(true)),
                _ => Err("it did not open the file".into()),
            }
        })
    }

    /// Has `extension` do `what` with its document in the editor's tab `tab`: the user
    /// asked. The answer says whether there was something to do.
    pub fn custom_do(
        &mut self,
        extension: &str,
        tab: u64,
        what: CustomDo,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool, String>> {
        let params = json!({ "tab": tab, "what": what.word() });
        let asked = match self.host_of(extension, cx) {
            Ok(id) => self.ask_host(id, "knurl/customDo", params, true, cx),
            Err(why) => return Task::ready(Err(why.into())),
        };
        cx.background_spawn(async move { Ok(asked.await?["done"].as_bool() == Some(true)) })
    }

    /// Host `id` says whether a document of one of its extensions has unsaved changes.
    pub(super) fn custom_dirty(&mut self, id: u64, params: &Value, cx: &mut Context<Self>) {
        let (Some(tab), Some(dirty)) = (params["tab"].as_u64(), params["dirty"].as_bool()) else {
            return;
        };
        cx.emit(PageEvent::CustomDirty {
            server: id,
            tab,
            dirty,
        });
    }

    /// Whether host `id` is the one that runs `extension`.
    pub fn hosts_extension(&self, id: u64, extension: &str) -> bool {
        matches!(
            self.server(id).map(|server| &server.program),
            Some(Program::Host(program)) if program.has(extension)
        )
    }

    /// The user closed a page, or there can be none.
    pub fn page_closed(&self, key: PageKey) {
        let params = json!({ "page": key.page, "what": "closed" });
        self.tell_host(key.server, "knurl/pageDid", params);
    }

    fn tell_host(&self, id: u64, method: &str, params: Value) {
        if let Some(ServerState::Running { client, .. }) = self.server(id).map(|s| &s.state) {
            let _ = client.notify_raw(method, params);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_of_pages_is_read() {
        let load = json!({
            "page": 3, "do": "load", "html": "x", "scripts": true, "commands": false,
            "roots": ["/a"],
        });
        let (page, ask) = read(load).unwrap();
        assert_eq!(page, 3);
        assert!(matches!(ask, PageAsk::Load { scripts: true, .. }));
        // As the host writes a tab: its kind, and the tab of the last session it goes into.
        let open = json!({
            "page": 4, "do": "open", "extension": "a.b", "title": "T", "viewType": "kind",
            "beside": false, "focus": false, "retain": false, "revive": 9,
        });
        let (_, ask) = read(open).unwrap();
        let PageAsk::Open {
            view_type, revive, ..
        } = ask
        else {
            panic!("not an open: {ask:?}");
        };
        assert_eq!((view_type.as_deref(), revive), (Some("kind"), Some(9)));
        // An editor of a file names the file's tab.
        let open = json!({
            "page": 5, "do": "open", "extension": "a.b", "title": "a.x", "viewType": "kind",
            "custom": 12,
        });
        let (_, ask) = read(open).unwrap();
        assert!(
            matches!(
                ask,
                PageAsk::Open {
                    custom: Some(12),
                    revive: None,
                    ..
                }
            ),
            "{ask:?}"
        );
        let close = json!({ "page": 1, "do": "close" });
        assert_eq!(read(close), Some((1, PageAsk::Close)));
        for wrong in [
            json!({ "do": "close" }),
            json!({ "page": -1, "do": "close" }),
            json!({ "page": 1, "do": "run" }),
            json!({ "page": 1, "do": "post", "json": 5 }),
            Value::Null,
        ] {
            assert_eq!(read(wrong), None);
        }
        // Too much ends the page with a word, instead of leaving it blank.
        let big = "x".repeat(limits::MESSAGE + 1);
        let post = json!({ "page": 2, "do": "post", "json": big });
        assert!(matches!(read(post), Some((2, PageAsk::TooMuch { .. }))));
        let roots: Vec<_> = (0..=MAX_ROOTS).map(|n| format!("/{n}")).collect();
        let load = json!({
            "page": 2, "do": "load", "html": "", "scripts": false, "commands": false,
            "roots": roots,
        });
        assert!(matches!(read(load), Some((2, PageAsk::TooMuch { .. }))));
        let made_up = json!({ "page": 2, "do": "tooMuch", "why": "x" });
        assert_eq!(read(made_up), None, "not the extension's to say");
    }
}
