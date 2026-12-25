//! Servers beside a file's own: they add to it (ESLint's problems and fixes, Tailwind's
//! class names) and never replace it.
//!
//! One runs only when it is there (installed by the user, or in an extension the user
//! installed), the project says it uses it, and the folder is trusted. It gets the whole
//! open folder as its project, since the packages it needs are often in the top folder.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Either, join, join_all, select};
use gpui::{AppContext as _, BackgroundExecutor, Context, EntityId, SharedString, Task};
use lsp::lsp_types;
use lsp::position::{Encoding, range_from_lsp, to_lsp};
use lsp::{ServerSpec, registry, uri};
use serde_json::{Value, json};
use text::Rope;

use super::{
    Extensions, Hover, Kind, LanguageServers, MAX_SERVERS, MAX_SYNC_BYTES, Output, Program,
    RequestContext, ServerState, completion_item, hover_blocks, word_start,
};
use crate::extensions::ExtensionServer;
use editor::{Completions, Typed};

/// How long the answer of a file's own server waits for the ones beside it.
const PATIENCE: Duration = Duration::from_millis(700);

/// A server beside a file's own can only be started once this folder is trusted.
pub struct TrustNeeded(pub PathBuf);

impl gpui::EventEmitter<TrustNeeded> for LanguageServers {}

/// The answers of several servers asked the same, the first one's first. One that takes
/// longer than [`PATIENCE`] and the first one is left out.
pub(super) fn all<T, F>(
    asked: impl IntoIterator<Item = F>,
    executor: BackgroundExecutor,
) -> BoxFuture<'static, Vec<T>>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    all_within(asked, move || executor.timer(PATIENCE))
}

/// [`all`], with what makes a future that ends when it is too late.
fn all_within<T, F, L>(
    asked: impl IntoIterator<Item = F>,
    timer: impl Fn() -> L + Send + 'static,
) -> BoxFuture<'static, Vec<T>>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
    L: Future<Output = ()> + Send + 'static,
{
    let mut asked = asked.into_iter().map(|f| f.boxed()).collect::<Vec<_>>();
    async move {
        if asked.is_empty() {
            return Vec::new();
        }
        let first = asked.remove(0);
        let others: Vec<_> = asked
            .into_iter()
            .map(|answer| {
                let late = timer();
                async move {
                    futures::pin_mut!(late);
                    match select(answer, late).await {
                        Either::Left((answer, _)) => Some(answer),
                        Either::Right(_) => None,
                    }
                }
            })
            .collect();
        let (first, others) = join(first, join_all(others)).await;
        std::iter::once(first)
            .chain(others.into_iter().flatten())
            .collect()
    }
    .boxed()
}

impl RequestContext {
    pub(super) fn hover(self, offset: usize) -> impl Future<Output = Option<Hover>> + Send + use<> {
        let encoding = self.features.encoding;
        let request = self.client.request_raw::<Option<lsp_types::Hover>>(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": self.uri },
                "position": to_lsp(&self.rope, offset, encoding)
            }),
        );
        async move {
            let hover = request.await.ok()??;
            let blocks = hover_blocks(hover.contents);
            (!blocks.is_empty()).then(|| Hover {
                blocks,
                range: hover.range.map(|r| range_from_lsp(&self.rope, r, encoding)),
            })
        }
    }

    /// The server's completions that match the text before `offset`, best first if there
    /// were too many.
    pub(super) fn completions(
        self,
        offset: usize,
        trigger: Option<SharedString>,
    ) -> impl Future<Output = Completions> + Send + use<> {
        let encoding = self.features.encoding;
        let context = match &trigger {
            Some(t) => json!({ "triggerKind": 2, "triggerCharacter": t.as_ref() }),
            None => json!({ "triggerKind": 1 }),
        };
        let request = self
            .client
            .request_raw::<Option<lsp_types::CompletionResponse>>(
                "textDocument/completion",
                json!({
                    "textDocument": { "uri": self.uri },
                    "position": to_lsp(&self.rope, offset, encoding),
                    "context": context,
                }),
            );
        async move {
            let (items, incomplete) = match request.await.ok().flatten() {
                Some(lsp_types::CompletionResponse::Array(items)) => (items, false),
                Some(lsp_types::CompletionResponse::List(list)) => (list.items, list.is_incomplete),
                None => (Vec::new(), false),
            };
            let mut completions = narrowed(items, &self.rope, offset, encoding);
            completions.incomplete |= incomplete;
            completions
        }
    }
}

/// The items that match the text before `offset`, and the best of them if there are more
/// than are kept: a server may give every name it knows (Tailwind's 23,000 classes).
fn narrowed(
    items: Vec<lsp_types::CompletionItem>,
    rope: &Rope,
    offset: usize,
    encoding: Encoding,
) -> Completions {
    let word = word_start(rope, offset);
    let mut typed = Typed::new(rope, word, offset);
    let given = items.len();
    let mut fitting: Vec<(i32, lsp_types::CompletionItem)> = (items.into_iter())
        .filter_map(|item| {
            let start = replaced(&item).map_or(word, |r| range_from_lsp(rope, r, encoding).start);
            let filter = item.filter_text.as_ref().unwrap_or(&item.label);
            Some((typed.score(start, filter)?, item))
        })
        .collect();
    let narrowed = fitting.len() < given;
    let cut = fitting.len() > editor::MAX_COMPLETIONS;
    if cut {
        fn order(item: &lsp_types::CompletionItem) -> &String {
            item.sort_text.as_ref().unwrap_or(&item.label)
        }
        fitting.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| order(&a.1).cmp(order(&b.1))));
        fitting.truncate(editor::MAX_COMPLETIONS);
    }
    Completions {
        items: (fitting.into_iter())
            .filter_map(|(_, item)| completion_item(item, rope, offset, word, encoding))
            .collect(),
        incomplete: cut,
        narrowed,
    }
}

/// The text a completion replaces, if it says.
fn replaced(item: &lsp_types::CompletionItem) -> Option<lsp_types::Range> {
    Some(match item.text_edit.as_ref()? {
        lsp_types::CompletionTextEdit::Edit(edit) => edit.range,
        lsp_types::CompletionTextEdit::InsertAndReplace(edit) => edit.insert,
    })
}

impl LanguageServers {
    /// Looks for the servers beside the own one of document `id`, and starts them.
    pub(super) fn look_beside(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let looking = self.looking_beside(id, cx);
        if let Some(doc) = self.docs.get_mut(&id) {
            doc.looked |= looking.is_none();
            doc.looking = looking;
        }
        self.pass_questions(cx);
    }

    /// The search of [`Self::look_beside`]; `None` if there is nothing to look for.
    fn looking_beside(&self, id: EntityId, cx: &mut Context<Self>) -> Option<Task<()>> {
        let doc = self.docs.get(&id)?;
        let folder = (doc.folder.clone()).filter(|f| doc.path.starts_with(f))?;
        if !self.enabled() || doc.rope.len_bytes() > MAX_SYNC_BYTES {
            return None;
        }
        let has = |spec: &ServerSpec| {
            (doc.beside.iter()).any(|id| self.server(*id).is_some_and(|s| s.spec.id == spec.id))
        };
        let store = Extensions::global(cx);
        let wanted: Vec<_> = registry::beside(doc.language)
            .filter(|spec| !self.is_off(spec) && !has(spec))
            .map(|spec| {
                let store = store.as_ref().map(|s| s.read(cx));
                let extension = store.and_then(|s| s.server(spec.id)).cloned();
                (spec, self.sought(spec), extension)
            })
            .collect();
        if wanted.is_empty() {
            return None;
        }
        let vue = registry::server_by_id(lsp::vue::SERVER).map(|spec| self.sought(spec));
        let path = doc.path.clone();
        Some(cx.spawn(async move |this, cx| {
            let (file, project) = (path.clone(), folder.clone());
            let found: Vec<_> = cx
                .background_spawn(async move {
                    (wanted.into_iter())
                        .filter(|(spec, ..)| spec.is_used(&file, &project))
                        .filter_map(|(spec, sought, extension)| {
                            let program = match spec.id {
                                lsp::vue::TYPESCRIPT => sought.find_for_vue(vue.as_ref()?),
                                _ => sought.find(),
                            };
                            Some((spec, program.or(extension.map(Program::Extension))?))
                        })
                        .collect()
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(doc) = this.docs.get_mut(&id).filter(|doc| doc.path == path) else {
                    return;
                };
                doc.looked = true;
                if !found.is_empty() && !this.trust.is_trusted(&folder) {
                    cx.emit(TrustNeeded(folder));
                    return;
                }
                for (spec, program) in found {
                    this.add_beside(id, spec, program, &folder, cx);
                }
                this.pass_questions(cx);
            })
            .ok();
        }))
    }

    /// [`Self::look_beside`] for every document: a server or a project's settings are new.
    pub(super) fn look_beside_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<EntityId> = self.docs.keys().copied().collect();
        for id in ids {
            self.look_beside(id, cx);
        }
    }

    fn add_beside(
        &mut self,
        id: EntityId,
        spec: &'static ServerSpec,
        program: Program,
        root: &Path,
        cx: &mut Context<Self>,
    ) {
        if matches!(&program, Program::Extension(server) if !server.has_node()) {
            let words = format!("It was not started: it needs {}.", ExtensionServer::NEEDS);
            Output::write(spec.id, &words, Kind::Warning, cx);
            return;
        }
        let existing = (self.servers.iter())
            .position(|s| s.spec.id == spec.id && s.root == root)
            .filter(|index| !matches!(self.servers[*index].state, ServerState::Stopping));
        let index = match existing {
            Some(index) => index,
            None if self.servers.len() >= MAX_SERVERS => {
                let words = "It was not started: too many language servers are running.";
                Output::write(spec.id, words, Kind::Warning, cx);
                return;
            }
            None => {
                self.start(spec, program, root.to_path_buf(), cx);
                self.servers.len() - 1
            }
        };
        let server = self.servers[index].id;
        // Taken out, so that it can be changed together with the server.
        let Some(mut doc) = self.docs.remove(&id) else {
            return;
        };
        if !doc.beside.contains(&server) {
            doc.beside.push(server);
            self.join(index, id, &mut doc, cx);
        }
        self.docs.insert(id, doc);
        cx.notify();
    }

    /// Files in the open folder changed on disk (`None`: any may have).
    pub fn files_changed(&mut self, paths: Option<&[PathBuf]>, cx: &mut Context<Self>) {
        let Some(paths) = paths else {
            self.look_beside_all(cx);
            self.ask_again(None, None, cx);
            return;
        };
        self.tell_changes(paths);
        // Packages bring thousands of package.json files that say nothing about a project.
        let of_a_package = |path: &Path| {
            path.components()
                .any(|part| part == Component::Normal("node_modules".as_ref()))
        };
        let matters =
            |spec: &ServerSpec, path: &Path| spec.is_settings_file(path) && !of_a_package(path);
        if !(paths.iter()).any(|path| registry::BESIDE.iter().any(|spec| matters(spec, path))) {
            return;
        }
        let mut told = Vec::new();
        for server in &self.servers {
            let ServerState::Running { client, .. } = &server.state else {
                continue;
            };
            let changes: Vec<Value> = (paths.iter())
                .filter(|path| path.starts_with(&server.root) && matters(server.spec, path))
                .filter_map(|path| Some(json!({ "uri": uri::from_path(path)?, "type": 2 })))
                .take(100)
                .collect();
            if !changes.is_empty() {
                let _ = client.notify_raw(
                    "workspace/didChangeWatchedFiles",
                    json!({ "changes": changes }),
                );
                told.push(server.id);
            }
        }
        for id in told {
            self.ask_again(None, Some(id), cx);
        }
        self.look_beside_all(cx);
    }

    /// What ESLint's server asks its extension.
    pub(super) fn eslint_request(
        &mut self,
        id: u64,
        request: Value,
        method: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server(id) else {
            return;
        };
        let ServerState::Running { client, .. } = &server.state else {
            return;
        };
        let _ = client.respond(request, Ok(Value::Null));
        // Only after the user chose "Show documentation".
        if method == "eslint/openDoc" && server.acting.now() {
            if let Some(page) = params["url"].as_str().filter(|u| is_web_page(u)) {
                cx.open_url(page);
            }
            return;
        }
        let file = (params["source"]["uri"].as_str().and_then(uri::to_path))
            .and_then(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let words = match method {
            "eslint/noLibrary" => format!(
                "{file} is not checked: the project has no ESLint of its own. Install it with \
                 \"npm install --save-dev eslint\", then restart the language server."
            ),
            "eslint/noConfig" => format!("{file} is not checked: ESLint found no settings for it."),
            _ => return,
        };
        self.complain(id, words, Kind::Warning, cx);
    }
}

/// Whether an address from a server may be opened in the browser.
fn is_web_page(address: &str) -> bool {
    address.len() <= 2048
        && address.starts_with("https://")
        && address.chars().all(|c| c.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_pages_are_opened() {
        assert!(is_web_page("https://eslint.org/docs/latest/rules/no-var"));
        for bad in [
            "http://a.b",
            "file:///c:/x.exe",
            "https://a b",
            "ms-settings:",
        ] {
            assert!(!is_web_page(bad), "{bad}");
        }
    }

    #[test]
    fn the_completions_that_fit_are_kept_however_many_there_are() {
        let rope = Rope::from_str("class=\"p-4 text-re");
        let offset = rope.len_chars();
        let item = |label: String| -> lsp_types::CompletionItem {
            let at = |character: usize| json!({ "line": 0, "character": character });
            serde_json::from_value(json!({
                "label": label,
                "textEdit": {
                    "range": { "start": at(offset - 7), "end": at(offset) },
                    "newText": label,
                },
            }))
            .unwrap()
        };
        // As from Tailwind: the one that is typed comes last, after more than are kept.
        let mut names: Vec<_> = (0..editor::MAX_COMPLETIONS + 10)
            .map(|n| format!("bg-red-{n}"))
            .collect();
        names.push("text-red-500".into());
        let given = names.iter().cloned().map(item).collect();
        let found = narrowed(given, &rope, offset, Encoding::Utf16);
        let labels: Vec<_> = found.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(labels, ["text-red-500"]);
        assert!(found.narrowed && !found.incomplete);

        // More fit than are kept: the best stay, and typing on asks again.
        let mut names: Vec<_> = (0..editor::MAX_COMPLETIONS + 10)
            .map(|n| format!("text-x-re-{n}"))
            .collect();
        names.push("text-red-500".into());
        let given = names.into_iter().map(item).collect();
        let found = narrowed(given, &rope, offset, Encoding::Utf16);
        assert_eq!(found.items.len(), editor::MAX_COMPLETIONS);
        assert_eq!(found.items[0].label.as_ref(), "text-red-500");
        assert!(found.incomplete && !found.narrowed);
    }

    #[test]
    fn a_slow_helper_does_not_hold_up_the_answer() {
        use futures::future::{pending, ready};
        let answers = |timer: fn() -> BoxFuture<'static, ()>| {
            let asked = [
                async { std::thread::yield_now() }.map(|_| "own").boxed(),
                ready("quick").boxed(),
                pending().boxed(),
            ];
            futures::executor::block_on(all_within(asked, timer))
        };
        assert_eq!(answers(|| ready(()).boxed()), ["own", "quick"]);
        let none: [BoxFuture<()>; 0] = [];
        let got = futures::executor::block_on(all_within(none, pending::<()>));
        assert!(got.is_empty());
    }
}
