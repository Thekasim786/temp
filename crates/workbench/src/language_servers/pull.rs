//! Asking for problems. Most servers tell a file's problems by themselves; some wait to be
//! asked: ESLint's always does. They are asked when a file is opened, a moment after the
//! last change, when it is saved, and when the server says that its answers changed.

use std::time::Duration;

use gpui::{AppContext as _, Context, EntityId};
use lsp::lsp_types::{self, PublishDiagnosticsParams, Uri};
use serde_json::{Value, json};

use super::{Doc, Kind, LanguageServers, MAX_PUBLISHED, Output, ServerState};

/// How long after a change they are asked, so that not every key does.
const SETTLE: Duration = Duration::from_millis(250);

impl LanguageServers {
    /// Whether server `id` has to be asked for problems.
    fn must_be_asked(&self, id: u64) -> bool {
        self.server(id).is_some_and(|server| {
            !server.pushes
                && matches!(&server.state,
                    ServerState::Running { features, .. } if features.pull_diagnostics)
        })
    }

    /// Server `id` told problems by itself: it needs no asking.
    pub(super) fn tells_problems(&mut self, id: u64) {
        if let Some(server) = self.server_mut(id).filter(|s| !s.pushes) {
            server.pushes = true;
            for doc in self.docs.values_mut() {
                doc.pulls.remove(&id);
            }
        }
    }

    /// Asks again for the problems of document `id` (or of all), from `server` (or all).
    pub(super) fn ask_again(
        &mut self,
        id: Option<EntityId>,
        server: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let asked: Vec<u64> = (self.servers.iter().map(|s| s.id))
            .filter(|s| server.is_none_or(|only| only == *s) && self.must_be_asked(*s))
            .collect();
        if asked.is_empty() {
            return;
        }
        let ids: Vec<EntityId> = match id {
            Some(id) => vec![id],
            None => self.docs.keys().copied().collect(),
        };
        for id in ids {
            // Taken out, so that it can be changed while the servers are read.
            let Some(mut doc) = self.docs.remove(&id) else {
                continue;
            };
            for server in &asked {
                if doc.is_open_on(*server) {
                    self.ask_soon(id, &mut doc, *server, SETTLE, cx);
                }
            }
            self.docs.insert(id, doc);
        }
    }

    /// Asks `server` for the problems of `doc` after `delay`, in place of a question that
    /// is still waiting or unanswered.
    pub(super) fn ask_soon(
        &self,
        id: EntityId,
        doc: &mut Doc,
        server: u64,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        if !self.must_be_asked(server) {
            return;
        }
        let asking = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let asked = this.update(cx, |this, _| {
                let doc = this.docs.get(&id)?;
                let context = this.context_of(id, server)?;
                let uri: Uri = context.uri.parse().ok()?;
                let request = context.client.request_raw::<Value>(
                    "textDocument/diagnostic",
                    json!({ "textDocument": { "uri": context.uri } }),
                );
                Some((request, uri, doc.version))
            });
            let Ok(Some((request, uri, version))) = asked else {
                return;
            };
            // The answer can be large: read off the UI thread.
            let read = cx.background_spawn(async move {
                let report = request.await.map_err(|err| err.to_string())?;
                Ok::<_, String>(
                    problems_in(report).map(|diagnostics| PublishDiagnosticsParams {
                        uri,
                        diagnostics,
                        version: Some(version),
                    }),
                )
            });
            let read = read.await;
            this.update(cx, |this, cx| match read {
                Ok(Some(problems)) => {
                    if let Some(server) = this.server_mut(server) {
                        server.complaint = None;
                    }
                    this.publish(server, problems, cx);
                }
                Ok(None) => {}
                Err(err) => this.complain(server, err, Kind::Error, cx),
            })
            .ok();
        });
        doc.pulls.insert(server, asking);
    }

    /// Writes down what went wrong with a server, once until something else does: it would
    /// go wrong with every key.
    pub(super) fn complain(&mut self, id: u64, words: String, kind: Kind, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(id) else {
            return;
        };
        if server.complaint.as_ref() != Some(&words) {
            Output::write(server.spec.id, &words, kind, cx);
            server.complaint = Some(words);
        }
    }
}

/// The problems in a server's answer; `None` when they are as they were.
fn problems_in(mut report: Value) -> Option<Vec<lsp_types::Diagnostic>> {
    if report["kind"] != "full" {
        return None;
    }
    let Value::Array(items) = report["items"].take() else {
        return Some(Vec::new());
    };
    // One that can't be read does not hide the others.
    let items = items.into_iter().take(MAX_PUBLISHED);
    Some(
        items
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_is_read_one_problem_at_a_time() {
        let range = json!({
            "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 3 }
        });
        let report = json!({ "kind": "full", "items": [
            { "message": "Unexpected var", "severity": 1, "code": "no-var", "range": range },
            { "message": "no place" }
        ]});
        let read = problems_in(report).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].message, "Unexpected var");
        assert_eq!(
            problems_in(json!({ "kind": "unchanged", "resultId": "1" })),
            None
        );
        assert_eq!(problems_in(json!({ "kind": "full" })), Some(Vec::new()));
        assert_eq!(problems_in(Value::Null), None);
    }
}
