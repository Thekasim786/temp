//! `knurl-agent mcp`: the tools of Knurl's plugins for any other agent, over the
//! Model Context Protocol on standard input and output.
//!
//! - It speaks the version of 2026-07-28, where each request says for itself what it
//!   needs, and the ones before it, which begin with `initialize`.
//! - It offers tools only. What a plugin may do is what it may do everywhere: read the
//!   folder with the permission for it, and nothing else. No agent gets more through it.
//! - Calls run side by side, each on a thread of its own, so that one can be cancelled
//!   while it works. When the input ends, so does the program, and the plugins with it.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use agent_providers::Cancel;
use jsonrpc::transport::{read_line_message, write_line_message};
use serde_json::{Map, Value, json};

use crate::plugin_tools::PluginTool;

const MODERN: &str = "2026-07-28";
/// Versions that begin with `initialize`, the newest first.
const WITH_HANDSHAKE: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// What a request of the modern version says about itself.
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const UNSUPPORTED_VERSION: i64 = -32022;

/// Calls at work at once. Each may hold a plugin's memory.
const MAX_CALLS: usize = 8;
/// Longest answer of a tool, in bytes: an agent reads all of it.
const MAX_ANSWER: usize = 64 * 1024;
/// How long a client may keep the list of tools. It stays as it is while this runs.
const LIST_IS_GOOD_FOR_MS: u64 = 3_600_000;

type Problem = (i64, String, Option<Value>);

fn problem(code: i64, words: impl Into<String>) -> Problem {
    (code, words.into(), None)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a tool does with its arguments; the plugins in the program, something simple in
/// the tests.
pub trait Tools: Send + Sync + 'static {
    /// As the protocol lists them.
    fn list(&self) -> Vec<Value>;
    fn has(&self, name: &str) -> bool;
    fn call(&self, name: &str, arguments: &Value, cancel: &Cancel) -> Result<String, String>;
}

pub struct PluginTools {
    pub tools: Vec<PluginTool>,
    /// The folder they may read, for those that may.
    pub root: Option<PathBuf>,
}

impl PluginTools {
    fn get(&self, name: &str) -> Option<&PluginTool> {
        self.tools.iter().find(|tool| tool.spec.name == name)
    }
}

impl Tools for PluginTools {
    fn list(&self) -> Vec<Value> {
        let tools = self.tools.iter().map(|tool| {
            json!({
                "name": tool.spec.name,
                "title": format!("{}: {}", tool.plugin, tool.own_name),
                "description": tool.spec.description,
                "inputSchema": tool.spec.schema,
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false,
                },
            })
        });
        tools.collect()
    }

    fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    fn call(&self, name: &str, arguments: &Value, cancel: &Cancel) -> Result<String, String> {
        let tool = self.get(name).ok_or("there is no such tool")?;
        tool.call(self.root.as_deref(), arguments, cancel.flag())
    }
}

/// How the client speaks, for the shape of an answer.
#[derive(Clone, Copy, PartialEq)]
enum Era {
    Modern,
    Handshake,
}

impl Era {
    /// Adds what every result of this version carries.
    fn complete(self, mut result: Value) -> Value {
        if let (Era::Modern, Some(fields)) = (self, result.as_object_mut()) {
            fields.insert("resultType".into(), "complete".into());
            fields.insert("_meta".into(), json!({ SERVER_KEY: server_info() }));
        }
        result
    }

    /// As [`Self::complete`], for an answer that may be kept.
    fn lasting(self, mut result: Value) -> Value {
        if let (Era::Modern, Some(fields)) = (self, result.as_object_mut()) {
            fields.insert("ttlMs".into(), LIST_IS_GOOD_FOR_MS.into());
            fields.insert("cacheScope".into(), "private".into());
        }
        self.complete(result)
    }
}

fn server_info() -> Value {
    json!({
        "name": "knurl-plugins",
        "title": "Knurl plugins",
        "version": env!("CARGO_PKG_VERSION"),
    })
}

fn capabilities() -> Value {
    json!({ "tools": {} })
}

struct Out<W>(Mutex<W>);

impl<W: Write> Out<W> {
    /// False when nobody reads any more.
    fn send(&self, id: &Value, answer: Result<Value, Problem>) -> bool {
        let mut message = json!({ "jsonrpc": "2.0", "id": id });
        match answer {
            Ok(result) => message["result"] = result,
            Err((code, words, data)) => {
                let mut error = json!({ "code": code, "message": words });
                if let Some(data) = data {
                    error["data"] = data;
                }
                message["error"] = error;
            }
        }
        write_line_message(&mut *lock(&self.0), message.to_string().as_bytes()).is_ok()
    }
}

/// By the request's id, as JSON text: 1 and "1" are two ids.
type Calls = Arc<Mutex<HashMap<String, Cancel>>>;

struct Server<T, W> {
    tools: Arc<T>,
    out: Arc<Out<W>>,
    calls: Calls,
    /// Whether an `initialize` came: requests need not name a version then.
    shook_hands: bool,
}

/// Answers `input` until it ends, or until nobody reads the answers.
pub fn serve<W>(mut input: impl BufRead, output: W, tools: impl Tools) -> Result<(), String>
where
    W: Write + Send + 'static,
{
    let mut server = Server {
        tools: Arc::new(tools),
        out: Arc::new(Out(Mutex::new(output))),
        calls: Calls::default(),
        shook_hands: false,
    };
    let end = loop {
        match read_line_message(&mut input) {
            Ok(Some(line)) => {
                if !server.message(&line) {
                    break Ok(());
                }
            }
            Ok(None) => break Ok(()),
            Err(e) => break Err(format!("The input could not be read: {e}.")),
        }
    };
    for cancel in lock(&server.calls).values() {
        cancel.cancel();
    }
    end
}

impl<T: Tools, W: Write + Send + 'static> Server<T, W> {
    /// Handles one line; false when nobody reads the answers.
    fn message(&mut self, line: &[u8]) -> bool {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            let words = problem(PARSE_ERROR, "This is not JSON.");
            return self.out.send(&Value::Null, Err(words));
        };
        let id = message.get("id").filter(|id| !id.is_null());
        let good_id = id.is_none_or(|id| id.is_string() || id.is_number());
        let method = message.get("method").and_then(Value::as_str);
        let (Some(method), true) = (method, good_id) else {
            // An answer to something never asked is nobody's question either.
            if message.get("result").is_some() || message.get("error").is_some() {
                return true;
            }
            let words = problem(INVALID_REQUEST, "This is not a JSON-RPC request.");
            return self.out.send(&Value::Null, Err(words));
        };
        let none = Map::new();
        let params = match message.get("params") {
            None => &none,
            Some(Value::Object(params)) => params,
            Some(_) => {
                return id.is_none_or(|id| {
                    let words = problem(INVALID_PARAMS, "The parameters must be an object.");
                    self.out.send(id, Err(words))
                });
            }
        };
        let Some(id) = id else {
            // The call keeps its place until its thread ends, so that cancelling and asking
            // again can't start threads without limit, nor reuse its id meanwhile.
            if method == "notifications/cancelled"
                && let Some(id) = params.get("requestId")
                && let Some(cancel) = lock(&self.calls).get(&id.to_string())
            {
                cancel.cancel();
            }
            return true;
        };
        match self.request(id, method, params) {
            Ok(Some(result)) => self.out.send(id, Ok(result)),
            // Answered when it is done.
            Ok(None) => true,
            Err(problem) => self.out.send(id, Err(problem)),
        }
    }

    fn era(&self, params: &Map<String, Value>) -> Result<Era, Problem> {
        let about = |key: &str| params.get("_meta").and_then(|meta| meta.get(key));
        let Some(version) = about(VERSION_KEY) else {
            return match self.shook_hands {
                true => Ok(Era::Handshake),
                false => Err(problem(
                    INVALID_PARAMS,
                    format!("The request lacks {VERSION_KEY} in _meta, and no initialize came."),
                )),
            };
        };
        if version.as_str() != Some(MODERN) {
            let data = json!({ "supported": [MODERN], "requested": version });
            let words = "Unsupported protocol version".to_owned();
            return Err((UNSUPPORTED_VERSION, words, Some(data)));
        }
        if !about(CAPABILITIES_KEY).is_some_and(Value::is_object) {
            let words = format!("The request lacks {CAPABILITIES_KEY} in _meta.");
            return Err(problem(INVALID_PARAMS, words));
        }
        Ok(Era::Modern)
    }

    /// The answer, or `None` for one that comes later.
    fn request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Option<Value>, Problem> {
        if method == "initialize" {
            self.shook_hands = true;
            let wanted = params.get("protocolVersion").and_then(Value::as_str);
            let version = (WITH_HANDSHAKE.into_iter())
                .find(|version| wanted == Some(version))
                .unwrap_or(WITH_HANDSHAKE[0]);
            return Ok(Some(json!({
                "protocolVersion": version,
                "capabilities": capabilities(),
                "serverInfo": server_info(),
            })));
        }
        let era = self.era(params)?;
        match method {
            "server/discover" => Ok(Some(era.lasting(json!({
                "supportedVersions": [MODERN],
                "capabilities": capabilities(),
            })))),
            // Gone from the modern version, and harmless.
            "ping" => Ok(Some(era.complete(json!({})))),
            "tools/list" => Ok(Some(era.lasting(json!({ "tools": self.tools.list() })))),
            "tools/call" => self.call(id, era, params).map(|()| None),
            _ => {
                let name: String = method.chars().take(100).collect();
                Err(problem(METHOD_NOT_FOUND, format!("Unknown method: {name}")))
            }
        }
    }

    fn call(&self, id: &Value, era: Era, params: &Map<String, Value>) -> Result<(), Problem> {
        let name = params.get("name").and_then(Value::as_str);
        let name = name.ok_or_else(|| problem(INVALID_PARAMS, "The tool's name is missing."))?;
        if !self.tools.has(name) {
            let shown: String = name.chars().take(100).collect();
            return Err(problem(INVALID_PARAMS, format!("Unknown tool: {shown}")));
        }
        let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
        if !arguments.is_object() {
            let words = "The arguments must be an object.";
            return Err(problem(INVALID_PARAMS, words));
        }
        let key = id.to_string();
        let cancel = Cancel::default();
        {
            let mut calls = lock(&self.calls);
            if calls.len() >= MAX_CALLS {
                let words = format!("{MAX_CALLS} calls are at work already; try again.");
                return Err(problem(INTERNAL_ERROR, words));
            }
            if calls.contains_key(&key) {
                let words = "A request with this id is at work already.";
                return Err(problem(INVALID_REQUEST, words));
            }
            calls.insert(key.clone(), cancel.clone());
        }
        let work = {
            let (tools, out, calls) = (self.tools.clone(), self.out.clone(), self.calls.clone());
            let (id, key, name) = (id.clone(), key.clone(), name.to_owned());
            move || {
                let (text, failed) = match tools.call(&name, &arguments, &cancel) {
                    Ok(text) => (text, false),
                    Err(why) => (why, true),
                };
                // Its place is given back now; one that was cancelled gets no answer.
                let cancelled = lock(&calls).remove(&key).is_none_or(|c| c.is_cancelled());
                if cancelled {
                    return;
                }
                let result = json!({
                    "content": [{ "type": "text", "text": shortened(text) }],
                    "isError": failed,
                });
                out.send(&id, Ok(era.complete(result)));
            }
        };
        let started = std::thread::Builder::new()
            .name("mcp-call".into())
            .spawn(work);
        if let Err(e) = started {
            lock(&self.calls).remove(&key);
            let words = format!("The call could not be started: {e}");
            return Err(problem(INTERNAL_ERROR, words));
        }
        Ok(())
    }
}

fn shortened(mut text: String) -> String {
    if text.len() > MAX_ANSWER {
        let end = text.floor_char_boundary(MAX_ANSWER);
        text.truncate(end);
        text.push_str("\n[The rest was left out: the answer is longer than 64 KB.]");
    }
    text
}

/// The folder given with `--dir`, whole.
pub fn root(dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    dir.map(|dir| {
        (dir.canonicalize().ok().filter(|dir| dir.is_dir()))
            .ok_or_else(|| format!("{} is not a folder.", dir.display()))
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, PipeWriter};
    use std::time::Duration;

    struct Two;

    impl Tools for Two {
        fn list(&self) -> Vec<Value> {
            vec![json!({ "name": "say", "inputSchema": { "type": "object" } })]
        }

        fn has(&self, name: &str) -> bool {
            ["say", "wait"].contains(&name)
        }

        fn call(&self, name: &str, arguments: &Value, cancel: &Cancel) -> Result<String, String> {
            while name == "wait" && !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            match arguments["text"].as_str() {
                Some(text) => Ok(text.into()),
                None => Err("no text".into()),
            }
        }
    }

    /// A client of a server that runs beside it.
    struct Client {
        to: PipeWriter,
        from: BufReader<std::io::PipeReader>,
    }

    impl Client {
        fn new() -> Self {
            let (input, to) = std::io::pipe().unwrap();
            let (from, output) = std::io::pipe().unwrap();
            std::thread::spawn(move || serve(BufReader::new(input), output, Two));
            Self {
                to,
                from: BufReader::new(from),
            }
        }

        fn say(&mut self, line: &str) {
            write_line_message(&mut self.to, line.as_bytes()).unwrap();
        }

        fn hear(&mut self) -> Value {
            let line = read_line_message(&mut self.from).unwrap().unwrap();
            serde_json::from_slice(&line).unwrap()
        }

        fn ask(&mut self, id: u32, method: &str, params: Value) -> Value {
            let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            self.say(&message.to_string());
            let answer = self.hear();
            assert_eq!(answer["id"], id);
            answer
        }
    }

    fn modern(mut params: Value) -> Value {
        params["_meta"] = json!({ VERSION_KEY: MODERN, CAPABILITIES_KEY: {} });
        params
    }

    #[test]
    fn a_client_of_today_asks_without_a_handshake() {
        let mut client = Client::new();
        let answer = client.ask(1, "server/discover", modern(json!({})));
        let result = &answer["result"];
        assert_eq!(result["supportedVersions"], json!([MODERN]));
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["capabilities"], json!({ "tools": {} }));
        assert_eq!(result["cacheScope"], "private");
        assert!(result["ttlMs"].is_u64() && result["_meta"][SERVER_KEY]["name"].is_string());

        let answer = client.ask(2, "tools/list", modern(json!({})));
        assert_eq!(answer["result"]["tools"][0]["name"], "say");
        let call = modern(json!({ "name": "say", "arguments": { "text": "hello" } }));
        let result = client.ask(3, "tools/call", call)["result"].clone();
        assert_eq!(
            result["content"],
            json!([{ "type": "text", "text": "hello" }])
        );
        assert_eq!(
            (&result["isError"], &result["resultType"]),
            (&json!(false), &json!("complete"))
        );
        // What a tool says about its arguments is for the model.
        let answer = client.ask(4, "tools/call", modern(json!({ "name": "say" })));
        assert_eq!(answer["result"]["isError"], true);
    }

    #[test]
    fn an_older_client_begins_with_initialize() {
        let mut client = Client::new();
        for (asked, given) in [
            ("2025-06-18", "2025-06-18"),
            ("1999-01-01", WITH_HANDSHAKE[0]),
        ] {
            let answer = client.ask(1, "initialize", json!({ "protocolVersion": asked }));
            assert_eq!(answer["result"]["protocolVersion"], given);
        }
        client.say(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert_eq!(client.ask(2, "ping", json!({}))["result"], json!({}));
        let result = client.ask(3, "tools/list", json!({}))["result"].clone();
        // Nothing it does not know.
        assert_eq!(
            result.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["tools"]
        );
    }

    #[test]
    fn what_is_wrong_is_said_and_the_next_request_answered() {
        let mut client = Client::new();
        let code = |answer: Value| answer["error"]["code"].as_i64();
        client.say("{nonsense");
        assert_eq!(code(client.hear()), Some(PARSE_ERROR));
        client.say(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#);
        assert_eq!(code(client.hear()), Some(INVALID_REQUEST));
        assert_eq!(
            code(client.ask(1, "tools/list", json!({}))),
            Some(INVALID_PARAMS)
        );
        assert_eq!(
            code(client.ask(1, "tools/list", json!([]))),
            Some(INVALID_PARAMS)
        );
        let old = json!({ "_meta": { VERSION_KEY: "1900-01-01", CAPABILITIES_KEY: {} } });
        let answer = client.ask(2, "tools/list", old);
        assert_eq!(answer["error"]["data"]["supported"], json!([MODERN]));
        assert_eq!(answer["error"]["data"]["requested"], "1900-01-01");
        assert_eq!(code(answer), Some(UNSUPPORTED_VERSION));
        let half = json!({ "_meta": { VERSION_KEY: MODERN } });
        assert_eq!(
            code(client.ask(3, "tools/list", half)),
            Some(INVALID_PARAMS)
        );
        let other = modern(json!({ "name": "other" }));
        assert_eq!(
            code(client.ask(4, "tools/call", other)),
            Some(INVALID_PARAMS)
        );
        let bad = modern(json!({ "name": "say", "arguments": [1] }));
        assert_eq!(code(client.ask(5, "tools/call", bad)), Some(INVALID_PARAMS));
        let unknown = client.ask(6, "resources/list", modern(json!({})));
        assert_eq!(code(unknown), Some(METHOD_NOT_FOUND));
        assert!(client.ask(7, "tools/list", modern(json!({})))["result"].is_object());
    }

    #[test]
    fn a_cancelled_call_gets_no_answer_and_others_go_on() {
        let mut client = Client::new();
        let wait = |id: usize| {
            let params = modern(json!({ "name": "wait", "arguments": { "text": "late" } }));
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
                .to_string()
        };
        for id in 0..MAX_CALLS {
            client.say(&wait(id));
        }
        client.say(&wait(99));
        let full = client.hear();
        assert_eq!(
            (&full["id"], full["error"]["code"].as_i64()),
            (&json!(99), Some(INTERNAL_ERROR))
        );
        client.say(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":0}}"#,
        );
        // Its place comes free once its thread has ended, which takes a moment: until
        // then the server is still full (review finding: it freed the place at once).
        let say = modern(json!({ "name": "say", "arguments": { "text": "now" } }));
        let answer = (100..200)
            .map(|id| {
                std::thread::sleep(Duration::from_millis(20));
                client.ask(id, "tools/call", say.clone())
            })
            .find(|answer| answer.get("result").is_some())
            .expect("the place came free");
        assert_eq!(answer["result"]["content"][0]["text"], "now");
        // A call with the id of one still at work is refused, not mixed up with it.
        client.say(&wait(1));
        let same = client.hear();
        assert_eq!(
            (&same["id"], same["error"]["code"].as_i64()),
            (&json!(1), Some(INVALID_REQUEST))
        );
        // At the end of the input the rest is cancelled too, and the server ends.
        drop(client.to);
        let left = std::iter::from_fn(|| read_line_message(&mut client.from).unwrap()).count();
        assert!(left < MAX_CALLS);
    }

    #[test]
    fn long_answers_are_cut_between_characters() {
        let cut = shortened("é".repeat(MAX_ANSWER));
        assert!(cut.len() < MAX_ANSWER + 100 && cut.contains("left out"));
        assert_eq!(shortened("short".into()), "short");
    }
}
