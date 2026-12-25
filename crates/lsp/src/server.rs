//! Starting a server and the `initialize` handshake: what we tell the server we can
//! do, and the plain summary of what it says it can do.

use std::path::Path;

use futures::channel::mpsc;
use lsp_types::{
    InitializeResult, ServerCapabilities, TextDocumentSyncCapability, TextDocumentSyncKind,
    TextDocumentSyncSaveOptions,
};
use serde_json::{Value, json};

use jsonrpc::process::{self, ServerProcess};
use jsonrpc::{Client, Error, Framing, Incoming, Options, Reply};

use crate::position::Encoding;

/// How LSP uses JSON-RPC: `Content-Length` framing, and `$/cancelRequest` for requests
/// the editor no longer needs.
pub const OPTIONS: Options = Options {
    framing: Framing::ContentLength,
    cancel_method: Some("$/cancelRequest"),
    answer: answer_trivially,
    thread_name: "lsp",
};

/// Server requests answered without the UI: we accept progress tokens and capability
/// registrations (features we do not use are simply not used).
fn answer_trivially(method: &str) -> Option<Reply> {
    match method {
        "window/workDoneProgress/create"
        | "client/registerCapability"
        | "client/unregisterCapability" => Some(Ok(Value::Null)),
        _ => None,
    }
}

/// A started server, before or after the handshake.
pub struct Connection {
    pub client: Client,
    pub process: ServerProcess,
    pub incoming: mpsc::Receiver<Incoming>,
}

/// Starts `program` with `args` in `root`. The handshake is [`initialize`].
pub fn start(program: &Path, args: &[String], root: &Path) -> std::io::Result<Connection> {
    let spawned = process::spawn(program, args, root)?;
    let (client, incoming) = Client::start(spawned.stdout, spawned.stdin, OPTIONS)?;
    Ok(Connection {
        client,
        process: spawned.process,
        incoming,
    })
}

/// How a server wants document changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncKind {
    None,
    Full,
    Incremental,
}

/// What a server can do, reduced to what the editor uses.
#[derive(Clone, Debug)]
pub struct Features {
    pub encoding: Encoding,
    pub open_close: bool,
    pub change: SyncKind,
    /// `Some(include_text)` when the server wants `didSave`.
    pub save: Option<bool>,
    pub hover: bool,
    pub definition: bool,
    /// The characters that open completion, when the server completes at all.
    pub completion: Option<Vec<String>>,
    pub references: bool,
    /// `Some(prepare)` when the server renames; `prepare` when it checks a place first.
    pub rename: Option<bool>,
    pub formatting: bool,
    pub range_formatting: bool,
    /// Characters that open and that update signature help, when the server has it.
    pub signature_help: Option<(Vec<String>, Vec<String>)>,
    /// `Some(resolve)` when the server has code actions; `resolve` when their edits
    /// are filled in on request.
    pub code_actions: Option<bool>,
    /// The kinds of code actions it has; empty when it did not say.
    pub action_kinds: Vec<String>,
    /// Commands the server runs itself (`workspace/executeCommand`).
    pub commands: Vec<String>,
    pub implementation: bool,
    pub type_definition: bool,
    pub document_symbols: bool,
    pub workspace_symbols: bool,
    /// Other places the symbol at the cursor appears in the same file.
    pub document_highlight: bool,
    pub inlay_hints: bool,
    /// What names are, to color them.
    pub semantic_tokens: Option<SemanticLegend>,
    /// `Some(resolve)` when it has code lenses; `resolve` when it fills them in on request.
    pub code_lens: Option<bool>,
    /// It is asked for a file's problems instead of telling them by itself.
    pub pull_diagnostics: bool,
}

impl Features {
    pub fn from_capabilities(caps: &ServerCapabilities) -> Self {
        let (open_close, change, save) = match &caps.text_document_sync {
            None => (false, SyncKind::None, None),
            Some(TextDocumentSyncCapability::Kind(kind)) => {
                (*kind != TextDocumentSyncKind::NONE, sync_kind(*kind), None)
            }
            Some(TextDocumentSyncCapability::Options(o)) => (
                o.open_close.unwrap_or(false),
                o.change.map_or(SyncKind::None, sync_kind),
                match &o.save {
                    None => None,
                    Some(TextDocumentSyncSaveOptions::Supported(on)) => on.then_some(false),
                    Some(TextDocumentSyncSaveOptions::SaveOptions(s)) => {
                        Some(s.include_text.unwrap_or(false))
                    }
                },
            ),
        };
        Self {
            encoding: Encoding::from_capability(caps.position_encoding.as_ref()),
            open_close,
            change,
            save,
            hover: match &caps.hover_provider {
                Some(lsp_types::HoverProviderCapability::Simple(on)) => *on,
                Some(lsp_types::HoverProviderCapability::Options(_)) => true,
                None => false,
            },
            definition: enabled(&caps.definition_provider),
            completion: caps
                .completion_provider
                .as_ref()
                .map(|c| triggers(c.trigger_characters.as_deref())),
            references: enabled(&caps.references_provider),
            rename: match &caps.rename_provider {
                Some(lsp_types::OneOf::Left(on)) => on.then_some(false),
                Some(lsp_types::OneOf::Right(o)) => Some(o.prepare_provider.unwrap_or(false)),
                None => None,
            },
            formatting: enabled(&caps.document_formatting_provider),
            range_formatting: enabled(&caps.document_range_formatting_provider),
            signature_help: caps.signature_help_provider.as_ref().map(|s| {
                (
                    triggers(s.trigger_characters.as_deref()),
                    triggers(s.retrigger_characters.as_deref()),
                )
            }),
            code_actions: match &caps.code_action_provider {
                Some(lsp_types::CodeActionProviderCapability::Simple(on)) => on.then_some(false),
                Some(lsp_types::CodeActionProviderCapability::Options(o)) => {
                    Some(o.resolve_provider.unwrap_or(false))
                }
                None => None,
            },
            action_kinds: match &caps.code_action_provider {
                Some(lsp_types::CodeActionProviderCapability::Options(o)) => {
                    (o.code_action_kinds.iter().flatten())
                        .map(|kind| kind.as_str())
                        .filter(|kind| kind.len() <= 128)
                        .take(64)
                        .map(str::to_owned)
                        .collect()
                }
                _ => Vec::new(),
            },
            commands: caps
                .execute_command_provider
                .as_ref()
                .map(|c| {
                    c.commands
                        .iter()
                        .filter(|c| !c.is_empty() && c.len() <= 256)
                        .take(512)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            implementation: match &caps.implementation_provider {
                Some(lsp_types::ImplementationProviderCapability::Simple(on)) => *on,
                Some(lsp_types::ImplementationProviderCapability::Options(_)) => true,
                None => false,
            },
            type_definition: match &caps.type_definition_provider {
                Some(lsp_types::TypeDefinitionProviderCapability::Simple(on)) => *on,
                Some(lsp_types::TypeDefinitionProviderCapability::Options(_)) => true,
                None => false,
            },
            document_symbols: enabled(&caps.document_symbol_provider),
            workspace_symbols: enabled(&caps.workspace_symbol_provider),
            document_highlight: enabled(&caps.document_highlight_provider),
            inlay_hints: enabled(&caps.inlay_hint_provider),
            semantic_tokens: (caps.semantic_tokens_provider.as_ref()).and_then(legend),
            code_lens: (caps.code_lens_provider.as_ref()).map(|c| c.resolve_provider == Some(true)),
            pull_diagnostics: caps.diagnostic_provider.is_some(),
        }
    }
}

/// The names of the kinds and modifiers in a server's semantic tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticLegend {
    pub types: Vec<String>,
    pub modifiers: Vec<String>,
    /// It answers for a part of a file, and for a whole one.
    pub range: bool,
    pub full: bool,
}

fn legend(provider: &lsp_types::SemanticTokensServerCapabilities) -> Option<SemanticLegend> {
    use lsp_types::{SemanticTokensFullOptions as Full, SemanticTokensServerCapabilities as P};
    let options = match provider {
        P::SemanticTokensOptions(options) => options,
        P::SemanticTokensRegistrationOptions(o) => &o.semantic_tokens_options,
    };
    let (range, full) = (
        options.range == Some(true),
        !matches!(options.full, None | Some(Full::Bool(false))),
    );
    // Names keep their places: the numbers in the answers count them.
    let short = |name: &str| name.chars().take(64).collect();
    (range || full).then(|| SemanticLegend {
        types: (options.legend.token_types.iter().take(1024))
            .map(|t| short(t.as_str()))
            .collect(),
        modifiers: (options.legend.token_modifiers.iter().take(32))
            .map(|m| short(m.as_str()))
            .collect(),
        range,
        full,
    })
}

/// Whether a `bool | options` capability is on.
fn enabled<T>(capability: &Option<lsp_types::OneOf<bool, T>>) -> bool {
    match capability {
        Some(lsp_types::OneOf::Left(on)) => *on,
        Some(lsp_types::OneOf::Right(_)) => true,
        None => false,
    }
}

/// Trigger characters, bounded: a server could list any number of them.
fn triggers(list: Option<&[String]>) -> Vec<String> {
    list.into_iter()
        .flatten()
        .filter(|t| !t.is_empty() && t.chars().count() <= 4)
        .take(32)
        .cloned()
        .collect()
}

fn sync_kind(kind: TextDocumentSyncKind) -> SyncKind {
    if kind == TextDocumentSyncKind::FULL {
        SyncKind::Full
    } else if kind == TextDocumentSyncKind::INCREMENTAL {
        SyncKind::Incremental
    } else {
        SyncKind::None
    }
}

/// The `initialize` handshake. On success the server is ready for documents.
pub async fn initialize(
    client: &Client,
    root: &Path,
    initialization_options: Option<Value>,
) -> Result<(InitializeResult, Features), Error> {
    let params = initialize_params(root, initialization_options);
    let result: InitializeResult = client.request_raw("initialize", params).await?;
    let features = Features::from_capabilities(&result.capabilities);
    client.notify_raw("initialized", json!({}))?;
    Ok((result, features))
}

/// Asks the server to shut down, then to exit. The caller kills the process if it is
/// still running after a grace period.
pub async fn shutdown(client: &Client) {
    let _ = client.request_raw::<Value>("shutdown", Value::Null).await;
    let _ = client.notify_raw("exit", Value::Null);
}

fn initialize_params(root: &Path, initialization_options: Option<Value>) -> Value {
    let uri = crate::uri::from_path(root);
    let name = root.file_name().map_or_else(
        || root.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut params = json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "knurl", "version": env!("CARGO_PKG_VERSION") },
        "rootUri": uri,
        "rootPath": root.to_str(),
        "workspaceFolders": uri.as_ref().map(|uri| json!([{ "uri": uri, "name": name }])),
        "capabilities": {
            "general": { "positionEncodings": ["utf-8", "utf-16"] },
            "textDocument": {
                "synchronization": {
                    "dynamicRegistration": false,
                    "didSave": true,
                    "willSave": false,
                    "willSaveWaitUntil": false
                },
                "publishDiagnostics": {
                    "relatedInformation": false,
                    "versionSupport": true,
                    "tagSupport": { "valueSet": [1, 2] }
                },
                "hover": { "contentFormat": ["markdown", "plaintext"] },
                "completion": {
                    "contextSupport": true,
                    "completionItem": {
                        "snippetSupport": true,
                        "documentationFormat": ["markdown", "plaintext"],
                        "deprecatedSupport": true,
                        "labelDetailsSupport": true,
                        "insertReplaceSupport": false
                    },
                    "completionItemKind": { "valueSet": (1..=25).collect::<Vec<u32>>() }
                },
                "definition": { "linkSupport": true },
                "implementation": { "linkSupport": true },
                "typeDefinition": { "linkSupport": true },
                "references": {},
                "documentHighlight": {},
                "documentSymbol": {
                    "hierarchicalDocumentSymbolSupport": true,
                    "symbolKind": { "valueSet": (1..=26).collect::<Vec<u32>>() }
                },
                "inlayHint": {},
                "codeLens": {},
                "semanticTokens": {
                    "requests": { "range": true, "full": true },
                    "tokenTypes": [
                        "namespace", "type", "class", "enum", "interface", "struct",
                        "typeParameter", "parameter", "variable", "property", "enumMember",
                        "event", "function", "method", "macro", "keyword", "modifier",
                        "comment", "string", "number", "regexp", "operator", "decorator"
                    ],
                    "tokenModifiers": [
                        "declaration", "definition", "readonly", "static", "deprecated",
                        "abstract", "async", "modification", "documentation",
                        "defaultLibrary"
                    ],
                    "formats": ["relative"],
                    "overlappingTokenSupport": false,
                    "multilineTokenSupport": false,
                    // Strings, comments and keywords have their colors already.
                    "augmentsSyntaxTokens": true
                },
                "rename": { "prepareSupport": true },
                "formatting": {},
                "rangeFormatting": {},
                "signatureHelp": {
                    "contextSupport": true,
                    "signatureInformation": {
                        "documentationFormat": ["markdown", "plaintext"],
                        "parameterInformation": { "labelOffsetSupport": true },
                        "activeParameterSupport": true
                    }
                },
                "codeAction": {
                    "codeActionLiteralSupport": {
                        "codeActionKind": {
                            "valueSet": [
                                "", "quickfix", "refactor", "refactor.extract",
                                "refactor.inline", "refactor.rewrite", "source",
                                "source.organizeImports", "source.fixAll"
                            ]
                        }
                    },
                    "isPreferredSupport": true,
                    "disabledSupport": true,
                    "dataSupport": true,
                    "resolveSupport": { "properties": ["edit"] }
                }
            },
            "window": { "workDoneProgress": true },
            "workspace": {
                "applyEdit": true,
                "workspaceEdit": {
                    "documentChanges": true,
                    "resourceOperations": ["create", "rename", "delete"],
                    "failureHandling": "abort",
                    "normalizesLineEndings": true
                },
                "executeCommand": { "dynamicRegistration": false },
                "symbol": {
                    "symbolKind": { "valueSet": (1..=26).collect::<Vec<u32>>() }
                },
                "inlayHint": { "refreshSupport": true },
                "codeLens": { "refreshSupport": true },
                "semanticTokens": { "refreshSupport": true },
                "diagnostics": { "refreshSupport": true },
                "configuration": true,
                "workspaceFolders": true,
                "didChangeConfiguration": { "dynamicRegistration": false }
            },
            // What its code lenses may ask of the editor.
            "experimental": {
                "commands": {
                    "commands": ["rust-analyzer.runSingle", "rust-analyzer.showReferences"]
                }
            }
        }
    });
    if let Some(options) = initialization_options {
        params["initializationOptions"] = options;
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_are_read_from_either_capability_shape() {
        let caps: ServerCapabilities = serde_json::from_value(json!({
            "positionEncoding": "utf-8",
            "textDocumentSync": { "openClose": true, "change": 2, "save": { "includeText": true } },
            "hoverProvider": true,
            "definitionProvider": { "workDoneProgress": false },
            "completionProvider": { "triggerCharacters": [".", "::", "", "toolongtrigger"] },
            "renameProvider": { "prepareProvider": true },
            "documentFormattingProvider": true,
            "signatureHelpProvider": { "triggerCharacters": ["(", ","], "retriggerCharacters": [")"] },
            "codeActionProvider": { "resolveProvider": true, "codeActionKinds": ["quickfix"] },
            "executeCommandProvider": { "commands": ["apply", ""] },
            "implementationProvider": true,
            "documentSymbolProvider": { "label": "x" },
            "workspaceSymbolProvider": true,
            "inlayHintProvider": { "resolveProvider": false },
            "codeLensProvider": { "resolveProvider": true },
            "semanticTokensProvider": {
                "legend": { "tokenTypes": ["type", "other"], "tokenModifiers": ["readonly"] },
                "range": true,
                "full": { "delta": true }
            }
        }))
        .unwrap();
        let f = Features::from_capabilities(&caps);
        assert_eq!(f.encoding, Encoding::Utf8);
        assert!(f.open_close && f.hover && f.definition);
        assert_eq!(f.change, SyncKind::Incremental);
        assert_eq!(f.save, Some(true));
        assert_eq!(
            f.completion.unwrap(),
            vec![".".to_string(), "::".to_string()]
        );
        assert_eq!(f.rename, Some(true));
        assert!(f.formatting && !f.range_formatting && !f.references);
        assert_eq!(
            f.signature_help,
            Some((vec!["(".into(), ",".into()], vec![")".into()]))
        );
        assert_eq!(f.code_actions, Some(true));
        assert_eq!(f.action_kinds, ["quickfix"]);
        assert_eq!(f.commands, vec!["apply".to_string()]);
        assert!(f.implementation && !f.type_definition && f.document_symbols);
        assert!(f.workspace_symbols && !f.document_highlight && f.inlay_hints);
        assert_eq!(f.code_lens, Some(true));
        let legend = f.semantic_tokens.unwrap();
        assert!(legend.range && legend.full);
        assert_eq!(legend.types, ["type", "other"]);

        let caps: ServerCapabilities =
            serde_json::from_value(json!({ "textDocumentSync": 1 })).unwrap();
        let f = Features::from_capabilities(&caps);
        assert_eq!(f.encoding, Encoding::Utf16);
        assert!(f.open_close && !f.hover && !f.definition && f.completion.is_none());
        assert!(f.semantic_tokens.is_none() && f.code_lens.is_none());
        assert!(f.rename.is_none() && f.code_actions.is_none() && f.signature_help.is_none());
        assert_eq!((f.change, f.save), (SyncKind::Full, None));
    }

    #[test]
    fn initialize_params_name_the_root() {
        let root = std::env::temp_dir();
        let params = initialize_params(&root, Some(json!({ "x": 1 })));
        assert_eq!(params["rootUri"], json!(crate::uri::from_path(&root)));
        assert_eq!(params["initializationOptions"], json!({ "x": 1 }));
        assert_eq!(params["workspaceFolders"][0]["uri"], params["rootUri"]);
    }
}
