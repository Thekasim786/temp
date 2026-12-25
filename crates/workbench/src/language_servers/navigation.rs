//! Finding your way around: definitions, implementations and type definitions, the
//! symbols of a file and of the workspace, and the other places the symbol at the
//! cursor appears in its file.
//!
//! Every answer is bounded and converted on a background thread; positions in the
//! file being edited become char offsets in the text the request was made for.

use std::ops::Range;

use editor::{Buffer, SymbolHighlights};
use gpui::{App, AppContext, Entity, SharedString, Task};
use lsp::lsp_types::{self, SymbolKind};
use lsp::position::{Encoding, range_from_lsp, to_lsp};
use lsp::uri;
use serde_json::json;

use super::{LanguageServers, ServerState, Target};

/// Places kept from one definition / implementation answer.
const MAX_LOCATIONS: usize = 1_000;
/// Symbols kept from one file.
const MAX_DOCUMENT_SYMBOLS: usize = 20_000;
/// Symbols kept from each server for one workspace query.
const MAX_WORKSPACE_SYMBOLS: usize = 1_000;
/// Nesting followed in a file's symbol tree.
const MAX_DEPTH: usize = 64;
/// Highlights kept for one symbol.
const MAX_HIGHLIGHTS: usize = 5_000;
/// Longest symbol name or container kept.
const MAX_NAME: usize = 200;

/// What to look for at the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationKind {
    Definition,
    Implementation,
    TypeDefinition,
}

impl LocationKind {
    fn method(self) -> &'static str {
        match self {
            LocationKind::Definition => "textDocument/definition",
            LocationKind::Implementation => "textDocument/implementation",
            LocationKind::TypeDefinition => "textDocument/typeDefinition",
        }
    }

    /// Lowercase singular ("1 implementation").
    pub fn noun_one(self) -> &'static str {
        match self {
            LocationKind::Definition => "definition",
            LocationKind::Implementation => "implementation",
            LocationKind::TypeDefinition => "type definition",
        }
    }

    /// Lowercase plural, for messages ("No implementations found.").
    pub fn noun(self) -> &'static str {
        match self {
            LocationKind::Definition => "definitions",
            LocationKind::Implementation => "implementations",
            LocationKind::TypeDefinition => "type definitions",
        }
    }
}

/// A symbol in one file.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentSymbol {
    pub name: SharedString,
    /// What it is inside ("impl Shape", a class name), when known.
    pub container: Option<SharedString>,
    pub kind: SymbolKind,
    /// Nesting level, 0 at the top.
    pub depth: usize,
    /// Char offset of its name in the text the request was made for.
    pub start: usize,
}

/// A symbol found in the workspace.
#[derive(Clone, Debug)]
pub struct WorkspaceSymbol {
    pub name: SharedString,
    pub container: Option<SharedString>,
    pub kind: SymbolKind,
    pub target: Target,
}

impl LanguageServers {
    /// The definitions, implementations or type definitions of the symbol at `offset`.
    pub fn locations(
        &mut self,
        buffer: &Entity<Buffer>,
        offset: usize,
        kind: LocationKind,
        cx: &App,
    ) -> Option<Task<Result<Vec<Target>, String>>> {
        let ctx = self.symbol_context(buffer, cx, |features| match kind {
            LocationKind::Definition => features.definition,
            LocationKind::Implementation => features.implementation,
            LocationKind::TypeDefinition => features.type_definition,
        })?;
        let encoding = ctx.features.encoding;
        let request = ctx
            .client
            .request_raw::<Option<lsp_types::GotoDefinitionResponse>>(
                kind.method(),
                json!({
                    "textDocument": { "uri": ctx.uri },
                    "position": to_lsp(&ctx.rope, offset, encoding),
                }),
            );
        Some(cx.background_spawn(async move {
            let response = request.await.map_err(|e| e.to_string())?;
            Ok(targets(response, encoding))
        }))
    }

    /// The symbols of `buffer`'s file, in document order (a symbol before the ones
    /// inside it).
    pub fn document_symbols(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &App,
    ) -> Option<Task<Result<Vec<DocumentSymbol>, String>>> {
        let ctx = self.request_context(buffer, cx, |features| features.document_symbols)?;
        let encoding = ctx.features.encoding;
        let request = ctx
            .client
            .request_raw::<Option<lsp_types::DocumentSymbolResponse>>(
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": ctx.uri } }),
            );
        let rope = ctx.rope;
        Some(cx.background_spawn(async move {
            let response = request.await.map_err(|e| e.to_string())?;
            Ok(document_symbols(response, |r| {
                range_from_lsp(&rope, r, encoding).start
            }))
        }))
    }

    /// Symbols matching `query` from every running server that searches its
    /// workspace. Servers that fail are skipped unless all do.
    pub fn workspace_symbols(
        &self,
        query: &str,
        cx: &App,
    ) -> Option<Task<Result<Vec<WorkspaceSymbol>, String>>> {
        let requests: Vec<_> = self
            .servers
            .iter()
            .filter_map(|server| match &server.state {
                ServerState::Running {
                    client, features, ..
                } if features.workspace_symbols || self.searches_symbols(server.id) => Some((
                    features.encoding,
                    client.request_raw::<Option<lsp_types::WorkspaceSymbolResponse>>(
                        "workspace/symbol",
                        json!({ "query": query }),
                    ),
                )),
                _ => None,
            })
            .collect();
        if requests.is_empty() {
            return None;
        }
        Some(cx.background_spawn(async move {
            let mut out = Vec::new();
            let mut error = None;
            let mut answered = false;
            for (encoding, request) in requests {
                match request.await {
                    Ok(response) => {
                        answered = true;
                        out.extend(workspace_symbols(response, encoding));
                    }
                    Err(err) => error = Some(err.to_string()),
                }
            }
            match (answered, error) {
                (false, Some(err)) => Err(err),
                _ => Ok(out),
            }
        }))
    }

    /// The places in `buffer` where the symbol at `offset` appears, for the buffer
    /// version the request was made for.
    pub fn document_highlights(
        &mut self,
        buffer: &Entity<Buffer>,
        offset: usize,
        cx: &App,
    ) -> Option<Task<Option<SymbolHighlights>>> {
        let ctx = self.symbol_context(buffer, cx, |features| features.document_highlight)?;
        let encoding = ctx.features.encoding;
        let request = ctx
            .client
            .request_raw::<Option<Vec<lsp_types::DocumentHighlight>>>(
                "textDocument/documentHighlight",
                json!({
                    "textDocument": { "uri": ctx.uri },
                    "position": to_lsp(&ctx.rope, offset, encoding),
                }),
            );
        let (rope, version) = (ctx.rope, ctx.buffer_version);
        Some(cx.background_spawn(async move {
            let list = request.await.ok()??;
            let mut ranges: Vec<(Range<usize>, bool)> = list
                .into_iter()
                .take(MAX_HIGHLIGHTS)
                .map(|h| {
                    let write = h.kind == Some(lsp_types::DocumentHighlightKind::WRITE);
                    (range_from_lsp(&rope, h.range, encoding), write)
                })
                .filter(|(r, _)| !r.is_empty())
                .collect();
            ranges.sort_by_key(|(r, _)| (r.start, r.end));
            ranges.dedup_by(|a, b| a.0.start < b.0.end);
            Some(SymbolHighlights { version, ranges })
        }))
    }
}

/// The places in a definition-like answer, bounded.
pub(super) fn targets(
    response: Option<lsp_types::GotoDefinitionResponse>,
    encoding: Encoding,
) -> Vec<Target> {
    use lsp_types::GotoDefinitionResponse as R;
    let locations: Vec<(lsp_types::Uri, lsp_types::Range)> = match response {
        None => Vec::new(),
        Some(R::Scalar(l)) => vec![(l.uri, l.range)],
        Some(R::Array(list)) => list
            .into_iter()
            .take(MAX_LOCATIONS)
            .map(|l| (l.uri, l.range))
            .collect(),
        Some(R::Link(links)) => links
            .into_iter()
            .take(MAX_LOCATIONS)
            .map(|l| (l.target_uri, l.target_selection_range))
            .collect(),
    };
    let mut out: Vec<Target> = locations
        .into_iter()
        .filter_map(|(u, range)| {
            Some(Target {
                path: uri::to_path(u.as_str())?,
                range,
                encoding,
            })
        })
        .collect();
    // Servers sometimes list a place twice (a declaration and its definition).
    out.dedup_by(|a, b| a.path == b.path && a.range == b.range);
    out
}

/// A file's symbols in document order, from either answer shape. `start` turns a
/// server position range into a char offset.
fn document_symbols(
    response: Option<lsp_types::DocumentSymbolResponse>,
    start: impl Fn(lsp_types::Range) -> usize,
) -> Vec<DocumentSymbol> {
    let mut out = Vec::new();
    match response {
        None => {}
        Some(lsp_types::DocumentSymbolResponse::Flat(list)) => {
            for s in list.into_iter().take(MAX_DOCUMENT_SYMBOLS) {
                out.push(DocumentSymbol {
                    name: short(&s.name),
                    container: s.container_name.as_deref().map(short),
                    kind: s.kind,
                    depth: 0,
                    start: start(s.location.range),
                });
            }
            out.sort_by_key(|s| s.start);
        }
        Some(lsp_types::DocumentSymbolResponse::Nested(list)) => {
            // Depth first with an explicit stack: a deep tree cannot overflow ours.
            let mut stack: Vec<(lsp_types::DocumentSymbol, usize, Option<SharedString>)> =
                list.into_iter().rev().map(|s| (s, 0, None)).collect();
            while let Some((s, depth, container)) = stack.pop() {
                if out.len() >= MAX_DOCUMENT_SYMBOLS {
                    break;
                }
                let name = short(&s.name);
                if depth < MAX_DEPTH
                    && let Some(children) = s.children
                {
                    for child in children.into_iter().rev() {
                        stack.push((child, depth + 1, Some(name.clone())));
                    }
                }
                out.push(DocumentSymbol {
                    name,
                    container,
                    kind: s.kind,
                    depth,
                    start: start(s.selection_range),
                });
            }
        }
    }
    out
}

/// Symbols from one server's workspace answer, bounded.
fn workspace_symbols(
    response: Option<lsp_types::WorkspaceSymbolResponse>,
    encoding: Encoding,
) -> Vec<WorkspaceSymbol> {
    let place = |u: &lsp_types::Uri, range| {
        Some(Target {
            path: uri::to_path(u.as_str())?,
            range,
            encoding,
        })
    };
    match response {
        None => Vec::new(),
        Some(lsp_types::WorkspaceSymbolResponse::Flat(list)) => list
            .into_iter()
            .take(MAX_WORKSPACE_SYMBOLS)
            .filter_map(|s| {
                Some(WorkspaceSymbol {
                    name: short(&s.name),
                    container: s.container_name.as_deref().map(short),
                    kind: s.kind,
                    target: place(&s.location.uri, s.location.range)?,
                })
            })
            .collect(),
        Some(lsp_types::WorkspaceSymbolResponse::Nested(list)) => list
            .into_iter()
            .take(MAX_WORKSPACE_SYMBOLS)
            .filter_map(|s| {
                let target = match &s.location {
                    lsp_types::OneOf::Left(l) => place(&l.uri, l.range)?,
                    // Only the file is known: its start.
                    lsp_types::OneOf::Right(l) => place(&l.uri, lsp_types::Range::default())?,
                };
                Some(WorkspaceSymbol {
                    name: short(&s.name),
                    container: s.container_name.as_deref().map(short),
                    kind: s.kind,
                    target,
                })
            })
            .collect(),
    }
}

fn short(s: &str) -> SharedString {
    s.chars().take(MAX_NAME).collect::<String>().into()
}

/// A short word for a symbol kind, shown beside its name.
pub fn kind_name(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::FILE => "file",
        SymbolKind::MODULE => "module",
        SymbolKind::NAMESPACE => "namespace",
        SymbolKind::PACKAGE => "package",
        SymbolKind::CLASS => "class",
        SymbolKind::METHOD => "method",
        SymbolKind::PROPERTY => "property",
        SymbolKind::FIELD => "field",
        SymbolKind::CONSTRUCTOR => "constructor",
        SymbolKind::ENUM => "enum",
        SymbolKind::INTERFACE => "interface",
        SymbolKind::FUNCTION => "function",
        SymbolKind::VARIABLE => "variable",
        SymbolKind::CONSTANT => "constant",
        SymbolKind::STRING => "string",
        SymbolKind::NUMBER => "number",
        SymbolKind::BOOLEAN => "boolean",
        SymbolKind::ARRAY => "array",
        SymbolKind::OBJECT => "object",
        SymbolKind::KEY => "key",
        SymbolKind::NULL => "null",
        SymbolKind::ENUM_MEMBER => "variant",
        SymbolKind::STRUCT => "struct",
        SymbolKind::EVENT => "event",
        SymbolKind::OPERATOR => "operator",
        SymbolKind::TYPE_PARAMETER => "type parameter",
        _ => "symbol",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_symbols_are_flattened_in_document_order() {
        let response: lsp_types::DocumentSymbolResponse = serde_json::from_value(json!([
            {
                "name": "Shape", "kind": 23,
                "range": { "start": { "line": 1, "character": 0 }, "end": { "line": 3, "character": 1 } },
                "selectionRange": { "start": { "line": 1, "character": 11 }, "end": { "line": 1, "character": 16 } },
                "children": [{
                    "name": "radius", "kind": 8,
                    "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 2, "character": 20 } },
                    "selectionRange": { "start": { "line": 2, "character": 8 }, "end": { "line": 2, "character": 14 } }
                }]
            },
            {
                "name": "main", "kind": 12,
                "range": { "start": { "line": 5, "character": 0 }, "end": { "line": 7, "character": 1 } },
                "selectionRange": { "start": { "line": 5, "character": 3 }, "end": { "line": 5, "character": 7 } }
            }
        ]))
        .unwrap();
        let list = document_symbols(Some(response), |r| r.start.line as usize * 100);
        let names: Vec<_> = list
            .iter()
            .map(|s| (s.name.as_ref(), s.depth, s.container.as_deref(), s.start))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Shape", 0, None, 100),
                ("radius", 1, Some("Shape"), 200),
                ("main", 0, None, 500),
            ]
        );
    }

    #[test]
    fn flat_symbols_are_sorted_and_links_become_targets() {
        let response: lsp_types::DocumentSymbolResponse = serde_json::from_value(json!([
            { "name": "b", "kind": 12, "location": { "uri": "file:///a.rs",
              "range": { "start": { "line": 9, "character": 0 }, "end": { "line": 9, "character": 1 } } } },
            { "name": "a", "kind": 12, "containerName": "m", "location": { "uri": "file:///a.rs",
              "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 1 } } } }
        ]))
        .unwrap();
        let list = document_symbols(Some(response), |r| r.start.line as usize);
        assert_eq!(list[0].name.as_ref(), "a");
        assert_eq!(list[0].container.as_deref(), Some("m"));
        assert_eq!(list[1].start, 9);

        let x = uri::from_path(&std::env::temp_dir().join("x.rs")).unwrap();
        let link: lsp_types::GotoDefinitionResponse = serde_json::from_value(json!([{
            "targetUri": x,
            "targetRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 4, "character": 0 } },
            "targetSelectionRange": { "start": { "line": 1, "character": 3 }, "end": { "line": 1, "character": 7 } }
        }]))
        .unwrap();
        let t = targets(Some(link), Encoding::Utf16);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].range.start, lsp_types::Position::new(1, 3));
        assert!(targets(None, Encoding::Utf8).is_empty());
    }

    #[test]
    fn workspace_symbols_without_a_range_point_at_the_file_start() {
        let shapes = uri::from_path(&std::env::temp_dir().join("shapes.rs")).unwrap();
        let response: lsp_types::WorkspaceSymbolResponse = serde_json::from_value(json!([
            { "name": "Shape", "kind": 23, "location": { "uri": shapes } },
            { "name": "far", "kind": 12, "location": { "uri": "https://example.com/x.rs" } }
        ]))
        .unwrap();
        let list = workspace_symbols(Some(response), Encoding::Utf8);
        // The web address is not a file: dropped.
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].target.range, lsp_types::Range::default());
        assert_eq!(kind_name(list[0].kind), "struct");
    }
}
