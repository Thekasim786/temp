//! `editor.codeActionsOnSave`: fixes made as a file is saved, such as ESLint's
//! (`source.fixAll.eslint`) or sorting the imports (`source.organizeImports`).
//!
//! Nobody looks at these before they are made, so they can do less than an action the user
//! picks: edits to the file being saved, and nothing else. No commands, no other files.

use editor::{Buffer, Formatted};
use futures::future::{Either, join_all, select};
use gpui::{App, AppContext as _, Entity, EntityId, Task};
use lsp::edits::Step;
use lsp::lsp_types::{CodeAction, CodeActionOrCommand, WorkspaceEdit};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use text::Rope;
use text::ops::Edit;

use super::LanguageServers;
use lsp::position::Encoding;

/// Most kinds of fixes made by one save.
const MAX_KINDS: usize = 16;
/// How long one server can take for a kind before the others' fixes go on without it.
const PATIENCE: Duration = Duration::from_millis(2000);

/// Kinds of code actions and whether saving runs them, from the setting.
#[derive(Debug, Default, PartialEq)]
struct Kinds(Vec<(String, bool)>);

/// Whether `kind` is `outer` or one of the kinds in it (`source.fixAll.eslint` is in
/// `source.fixAll`).
fn is_in(kind: &str, outer: &str) -> bool {
    kind.strip_prefix(outer)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

impl Kinds {
    /// Reads the setting in VS Code's shapes: kinds with `"explicit"`, `"always"` or
    /// `"never"` (`true` and `false` in older files), or a list of kinds. What a language's
    /// own block says is added to the general setting; a list replaces it.
    fn read(general: Option<&Value>, language: Option<&Value>) -> Self {
        let mut kinds: Vec<(String, bool)> = Vec::new();
        let mut set = |kind: &str, on: bool| {
            if let Some(known) = kinds.iter_mut().find(|(k, _)| k == kind) {
                known.1 = on;
            } else if !kind.is_empty() && kind.len() <= 128 && kinds.len() < MAX_KINDS {
                kinds.push((kind.to_owned(), on));
            }
        };
        let list = |value: &Value| value.is_array();
        let general = general.filter(|_| !language.is_some_and(list));
        for value in [general, language].into_iter().flatten() {
            match value {
                Value::Array(list) => {
                    (list.iter().filter_map(Value::as_str)).for_each(|kind| set(kind, true));
                }
                Value::Object(map) => {
                    for (kind, when) in map {
                        let on = match when {
                            Value::Bool(on) => *on,
                            Value::String(when) => when == "explicit" || when == "always",
                            _ => false,
                        };
                        set(kind, on);
                    }
                }
                _ => {}
            }
        }
        Self(kinds)
    }

    /// Whether saving runs an action of `kind`: what is said of the closest kind counts.
    fn runs(&self, kind: &str) -> bool {
        (self.0.iter())
            .filter(|(outer, _)| is_in(kind, outer))
            .max_by_key(|(outer, _)| outer.len())
            .is_some_and(|(_, on)| *on)
    }

    /// The kinds to ask for, in order: not those that come with another one.
    fn asked(&self) -> impl Iterator<Item = &str> {
        let on = |(kind, on): &&(String, bool)| *on && !kind.is_empty();
        self.0
            .iter()
            .filter(on)
            .map(|(k, _)| k.as_str())
            .filter(|kind| {
                !(self.0.iter()).any(|(outer, on)| *on && outer != kind && is_in(kind, outer))
            })
    }
}

/// The edits of an action to the file at `path`, if that is all it does.
fn own_edits(
    edit: WorkspaceEdit,
    path: &Path,
    version: Option<i32>,
    rope: &Rope,
    encoding: Encoding,
) -> Option<Vec<Edit>> {
    let mut edits = Vec::new();
    for step in lsp::edits::workspace_edit(edit).ok()? {
        match step {
            Step::Edit(file)
                if file.path == path && (file.version.is_none() || file.version == version) =>
            {
                edits.extend(file.edits);
            }
            _ => return None,
        }
    }
    lsp::edits::text_edits(rope, &edits, encoding).ok()
}

/// Adds the edits of another action to `edits`, unless some would change the same place:
/// then all of them wait for the next save.
fn add_edits(edits: &mut Vec<Edit>, more: Vec<Edit>) {
    let clash = more.iter().any(|new| {
        let next = edits.partition_point(|e| e.range.end < new.range.start);
        (edits.get(next)).is_some_and(|e| e.range.start <= new.range.end)
    });
    if !clash {
        edits.extend(more);
        edits.sort_by_key(|e| e.range.start);
    }
}

impl LanguageServers {
    fn save_kinds(&self, buffer: EntityId) -> Kinds {
        const KEY: &str = "editor.codeActionsOnSave";
        Kinds::read(
            self.settings.get(KEY),
            self.language_setting(buffer, None, KEY),
        )
    }

    /// The kinds of fixes to make before `buffer` is saved, in order.
    pub(super) fn fixes_on_save(&self, buffer: EntityId) -> Vec<String> {
        let kinds = self.save_kinds(buffer);
        kinds.asked().map(str::to_owned).collect()
    }

    /// The fixes of `kind` for the document, from all its servers. `None` when no server
    /// has any of that kind.
    pub(super) fn fix(
        &mut self,
        buffer: &Entity<Buffer>,
        kind: &str,
        cx: &App,
    ) -> Option<Task<Option<Formatted>>> {
        let id = buffer.entity_id();
        let kinds = self.save_kinds(id);
        let mut contexts = self.request_contexts(buffer, cx);
        contexts.retain(|context| {
            let offered = &context.features.action_kinds;
            context.features.code_actions.is_some()
                && (offered.is_empty() || offered.iter().any(|k| is_in(k, kind) || is_in(kind, k)))
        });
        let version = contexts.first()?.buffer_version;
        let document_version = self.server_version(id);
        let asked: Vec<_> = (contexts.into_iter())
            .map(|context| {
                let all = 0..context.rope.len_chars();
                let actions = self.ask_code_actions(&context, all, Some(kind));
                let late = cx.background_executor().timer(PATIENCE);
                let answer = async move {
                    let mut found = Vec::new();
                    for action in actions.await? {
                        let CodeActionOrCommand::CodeAction(mut action) = action.raw else {
                            continue;
                        };
                        if action.disabled.is_some() {
                            continue;
                        }
                        if action.edit.is_none() && context.features.code_actions == Some(true) {
                            let params = serde_json::to_value(&action).unwrap_or(Value::Null);
                            let resolved = (context.client)
                                .request_raw::<CodeAction>("codeAction/resolve", params);
                            action.edit = resolved.await.map_err(|e| e.to_string())?.edit;
                        }
                        let (Some(kind), Some(edit)) = (action.kind, action.edit) else {
                            continue;
                        };
                        let encoding = context.features.encoding;
                        let (path, rope) = (&context.path, &context.rope);
                        let edits = own_edits(edit, path, document_version, rope, encoding);
                        found.extend(edits.map(|edits| (kind.as_str().to_owned(), edits)));
                    }
                    Ok::<_, String>(found)
                };
                async move {
                    futures::pin_mut!(answer);
                    match select(answer, late).await {
                        Either::Left((answer, _)) => answer,
                        Either::Right(_) => Err("a language server took too long".to_owned()),
                    }
                }
            })
            .collect();
        let kind = kind.to_owned();
        Some(cx.background_spawn(async move {
            let mut edits = Vec::new();
            for answer in join_all(asked).await {
                match answer {
                    Ok(found) => {
                        for (_, more) in (found.into_iter())
                            .filter(|(found, _)| is_in(found, &kind) && kinds.runs(found))
                        {
                            add_edits(&mut edits, more);
                        }
                    }
                    Err(err) => eprintln!("{kind} on save: {err}"),
                }
            }
            Some(Formatted { version, edits })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn asked(kinds: &Kinds) -> Vec<&str> {
        kinds.asked().collect()
    }

    #[test]
    fn the_closest_kind_in_the_setting_decides() {
        let general = json!({
            "source.fixAll": "explicit",
            "source.fixAll.eslint": true,
            "source.fixAll.stylelint": "never",
            "source.organizeImports": "always",
            "source.sortMembers": 3,
            "": true
        });
        let kinds = Kinds::read(Some(&general), None);
        assert_eq!(asked(&kinds), ["source.fixAll", "source.organizeImports"]);
        assert!(kinds.runs("source.fixAll.ts") && kinds.runs("source.fixAll.eslint"));
        assert!(!kinds.runs("source.fixAll.stylelint") && !kinds.runs("source.fixAllOf"));
        assert!(!kinds.runs("quickfix") && !kinds.runs("source"));

        // A language adds to it; a list says all there is.
        let own = json!({ "source.fixAll": false });
        let kinds = Kinds::read(Some(&general), Some(&own));
        assert_eq!(
            asked(&kinds),
            ["source.fixAll.eslint", "source.organizeImports"]
        );
        assert!(!kinds.runs("source.fixAll.ts"));
        let own = json!(["source.organizeImports", 1, "source.fixAll"]);
        let kinds = Kinds::read(Some(&general), Some(&own));
        assert_eq!(asked(&kinds), ["source.organizeImports", "source.fixAll"]);

        for nothing in [json!(true), json!(null), json!({}), json!([])] {
            assert_eq!(asked(&Kinds::read(Some(&nothing), None)), [""; 0]);
        }
        let many: Vec<_> = (0..100).map(|i| format!("source.a{i}")).collect();
        let kinds = Kinds::read(Some(&json!(many)), None);
        assert_eq!(asked(&kinds).len(), MAX_KINDS);
    }

    #[test]
    fn only_edits_to_the_saved_file_are_made() {
        let dir = std::env::temp_dir();
        let (own, other) = (dir.join("a.js"), dir.join("b.js"));
        let rope = Rope::from_str("let a = 1\n");
        let change = |path: &Path, version: Value| {
            json!({
                "textDocument": { "uri": lsp::uri::from_path(path), "version": version },
                "edits": [{
                    "range": {
                        "start": { "line": 0, "character": 0 },
                        "end": { "line": 0, "character": 3 }
                    },
                    "newText": "const"
                }]
            })
        };
        let read = |changes: Value| {
            let edit = serde_json::from_value(json!({ "documentChanges": changes })).unwrap();
            own_edits(edit, &own, Some(4), &rope, Encoding::Utf16)
        };
        assert_eq!(read(json!([change(&own, json!(4))])).unwrap().len(), 1);
        assert_eq!(read(json!([change(&own, json!(null))])).unwrap().len(), 1);
        assert!(read(json!([change(&own, json!(3))])).is_none());
        let both = json!([change(&own, json!(4)), change(&other, json!(null))]);
        assert!(read(both).is_none());
        let delete = json!({ "kind": "delete", "uri": lsp::uri::from_path(&other) });
        assert!(read(json!([change(&own, json!(4)), delete])).is_none());
    }

    #[test]
    fn fixes_of_the_same_place_are_not_mixed() {
        let edit = |range, text: &str| Edit::new(range, text.to_owned());
        let mut edits = vec![edit(5..8, "a"), edit(20..20, "b")];
        // One of the two touches an edit that is there: neither is made.
        add_edits(&mut edits, vec![edit(0..1, "c"), edit(8..9, "d")]);
        add_edits(&mut edits, vec![edit(20..20, "e")]);
        assert_eq!(edits.len(), 2);
        add_edits(&mut edits, vec![edit(0..1, "c"), edit(10..12, "d")]);
        let starts: Vec<_> = edits.iter().map(|e| e.range.start).collect();
        assert_eq!(starts, [0, 5, 10, 20]);
    }
}
