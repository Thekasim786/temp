//! Debug Adapter Protocol messages over an adapter's input and output.
//!
//! DAP uses the same `Content-Length` framing as LSP (shared with the `lsp` crate),
//! but its own message shape: every message has a `seq`, requests carry a `command`
//! and `arguments`, responses name the `request_seq` they answer and whether it
//! `success`ed, and events carry an `event` and a `body`.
//!
//! Two threads per adapter: a writer that drains a bounded queue into the adapter (so
//! the UI never blocks on a full pipe) and a reader that completes pending requests and
//! forwards events and the adapter's own requests (`runInTerminal`) through a bounded
//! channel, so an adapter that floods us is slowed down instead of buffered without
//! limit. Requests are futures; results are decoded where they are awaited.

use std::collections::HashMap;
use std::future::Future;
use std::io::{BufReader, Read, Write};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use futures::channel::{mpsc, oneshot};
use jsonrpc::transport::{read_message, write_message};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::types::Request as RequestType;

/// Messages waiting to be written before the adapter is considered hung.
const MAX_QUEUED_OUT: usize = 4096;
/// Incoming events and requests waiting for the UI.
const INCOMING_BOUND: usize = 1024;
/// Requests waiting for an answer at once.
const MAX_PENDING: usize = 1024;
/// Longest error message kept from an adapter.
const MAX_ERROR_CHARS: usize = 2000;

#[derive(Debug)]
pub enum Error {
    /// The connection is closed (the adapter exited or was stopped).
    Closed,
    /// Too many requests are already waiting for this adapter.
    Busy,
    /// The adapter answered that the request failed, with its message.
    Failed(String),
    /// The answer did not have the expected shape.
    Decode(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Closed => write!(f, "the debug adapter is not running"),
            Error::Busy => write!(f, "the debug adapter is not answering"),
            Error::Failed(message) => write!(f, "{message}"),
            Error::Decode(e) => write!(f, "the debug adapter sent an unexpected reply: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A message from the adapter for the UI.
#[derive(Debug)]
pub enum Incoming {
    Event {
        event: String,
        body: Value,
    },
    /// A request the UI must answer with [`Client::respond`].
    Request {
        seq: i64,
        command: String,
        arguments: Value,
    },
    /// The connection ended; nothing more will come.
    Closed {
        error: Option<String>,
    },
}

type Reply = Result<Value, String>;

struct Inner {
    out: SyncSender<Vec<u8>>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Reply>>>,
    next_seq: AtomicI64,
    closed: AtomicBool,
}

impl Inner {
    fn send(&self, message: &Value) -> Result<(), Error> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let body = serde_json::to_vec(message).map_err(Error::Decode)?;
        match self.out.try_send(body) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                // A full queue means the adapter stopped reading its input: hung.
                self.close();
                Err(Error::Closed)
            }
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        // Dropping the senders completes every waiting request with `Closed`.
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }

    fn seq(&self) -> i64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }
}

/// The client end of a connection. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// Starts the reader and writer threads over `reader` (the adapter's output) and
    /// `writer` (its input). Messages for the UI arrive on the returned receiver.
    pub fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> std::io::Result<(Self, mpsc::Receiver<Incoming>)> {
        let (out_tx, out_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_OUT);
        let (in_tx, in_rx) = mpsc::channel(INCOMING_BOUND);
        let inner = Arc::new(Inner {
            out: out_tx,
            pending: Mutex::new(HashMap::new()),
            next_seq: AtomicI64::new(1),
            closed: AtomicBool::new(false),
        });

        let writer_inner = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("dap-writer".into())
            .spawn(move || {
                let mut writer = writer;
                while let Ok(body) = out_rx.recv() {
                    if write_message(&mut writer, &body).is_err() {
                        if let Some(inner) = writer_inner.upgrade() {
                            inner.close();
                        }
                        break;
                    }
                }
            })?;

        let reader_inner = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("dap-reader".into())
            .spawn(move || read_loop(reader, reader_inner, in_tx))?;

        Ok((Self { inner }, in_rx))
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Sends request `R`; the returned future resolves to its response body.
    pub fn request<R: RequestType>(&self, arguments: &R::Arguments) -> Request<R::Response> {
        match serde_json::to_value(arguments) {
            Ok(arguments) => self.request_raw(R::COMMAND, arguments),
            Err(err) => Request::failed(Error::Decode(err)),
        }
    }

    pub fn request_raw<T>(&self, command: &str, arguments: Value) -> Request<T> {
        let seq = self.inner.seq();
        let (tx, rx) = oneshot::channel();
        match self.inner.pending.lock() {
            Ok(mut pending) if pending.len() < MAX_PENDING => {
                pending.insert(seq, tx);
            }
            Ok(_) => return Request::failed(Error::Busy),
            Err(_) => return Request::failed(Error::Closed),
        }
        let message = json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        });
        if let Err(err) = self.inner.send(&message) {
            self.forget(seq);
            return Request::failed(err);
        }
        Request {
            state: RequestState::Waiting(rx),
            forget: Some((self.clone(), seq)),
            _result: PhantomData,
        }
    }

    /// Answers a request the adapter sent: with a body, or with an error message.
    pub fn respond(&self, request_seq: i64, command: &str, reply: Reply) -> Result<(), Error> {
        let seq = self.inner.seq();
        let message = match reply {
            Ok(body) => json!({
                "seq": seq,
                "type": "response",
                "request_seq": request_seq,
                "command": command,
                "success": true,
                "body": body,
            }),
            Err(message) => json!({
                "seq": seq,
                "type": "response",
                "request_seq": request_seq,
                "command": command,
                "success": false,
                "message": message,
            }),
        };
        self.inner.send(&message)
    }

    /// Marks the connection closed: waiting requests fail and nothing more is sent.
    pub fn close(&self) {
        self.inner.close();
    }

    fn forget(&self, seq: i64) {
        if let Ok(mut pending) = self.inner.pending.lock() {
            pending.remove(&seq);
        }
    }
}

fn read_loop(
    reader: impl Read,
    inner: std::sync::Weak<Inner>,
    mut incoming: mpsc::Sender<Incoming>,
) {
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let error = loop {
        let body = match read_message(&mut reader) {
            Ok(Some(body)) => body,
            Ok(None) => break None,
            Err(err) => break Some(err.to_string()),
        };
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let Ok(Value::Object(mut message)) = serde_json::from_slice::<Value>(&body) else {
            // One garbled message is skipped rather than ending the connection.
            continue;
        };
        let forward = match message.get("type").and_then(Value::as_str) {
            Some("response") => {
                let Some(request_seq) = message.get("request_seq").and_then(Value::as_i64) else {
                    continue;
                };
                let reply = if message.get("success").and_then(Value::as_bool) == Some(true) {
                    Ok(message.remove("body").unwrap_or(Value::Null))
                } else {
                    Err(failure_message(&message))
                };
                let waiting = inner
                    .pending
                    .lock()
                    .ok()
                    .and_then(|mut p| p.remove(&request_seq));
                if let Some(tx) = waiting {
                    let _ = tx.send(reply);
                }
                continue;
            }
            Some("event") => {
                let Some(Value::String(event)) = message.remove("event") else {
                    continue;
                };
                Incoming::Event {
                    event,
                    body: message.remove("body").unwrap_or(Value::Null),
                }
            }
            Some("request") => {
                let (Some(seq), Some(Value::String(command))) = (
                    message.get("seq").and_then(Value::as_i64),
                    message.remove("command"),
                ) else {
                    continue;
                };
                Incoming::Request {
                    seq,
                    command,
                    arguments: message.remove("arguments").unwrap_or(Value::Null),
                }
            }
            _ => continue,
        };
        drop(inner);
        if futures::executor::block_on(futures::SinkExt::send(&mut incoming, forward)).is_err() {
            return;
        }
    };
    if let Some(inner) = inner.upgrade() {
        inner.close();
    }
    let _ = futures::executor::block_on(futures::SinkExt::send(
        &mut incoming,
        Incoming::Closed { error },
    ));
}

/// The text of a failed response: the body's error message with its `{variables}`
/// filled in when there is one, else the short `message`.
fn failure_message(response: &Map<String, Value>) -> String {
    let detail = response
        .get("body")
        .and_then(|b| b.get("error"))
        .and_then(|e| {
            let format = e.get("format")?.as_str()?;
            let variables = e.get("variables").and_then(Value::as_object);
            Some(fill_variables(format, variables))
        });
    let text = detail
        .or_else(|| {
            response
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "the request failed".to_string());
    cut(text, MAX_ERROR_CHARS)
}

/// Replaces `{name}` in `format` with the named variable, leaving unknown ones as they
/// are. One pass, so a variable's value is never expanded again.
fn fill_variables(format: &str, variables: Option<&Map<String, Value>>) -> String {
    let mut out = String::with_capacity(format.len());
    let mut rest = format;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let name = &after[..close];
                match variables.and_then(|v| v.get(name)).and_then(Value::as_str) {
                    Some(value) => out.push_str(value),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn cut(mut text: String, chars: usize) -> String {
    if let Some((at, _)) = text.char_indices().nth(chars) {
        text.truncate(at);
        text.push('…');
    }
    text
}

enum RequestState {
    Waiting(oneshot::Receiver<Reply>),
    Failed(Option<Error>),
    Done,
}

/// A request in flight. Resolves to its decoded response body.
pub struct Request<T> {
    state: RequestState,
    /// Removes the request from the pending table if it is dropped unanswered.
    forget: Option<(Client, i64)>,
    _result: PhantomData<fn() -> T>,
}

impl<T> Request<T> {
    fn failed(error: Error) -> Self {
        Self {
            state: RequestState::Failed(Some(error)),
            forget: None,
            _result: PhantomData,
        }
    }
}

impl<T: DeserializeOwned> Future for Request<T> {
    type Output = Result<T, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let result = match &mut this.state {
            RequestState::Waiting(rx) => match Pin::new(rx).poll(cx) {
                Poll::Pending => return Poll::Pending,
                // An absent body reads as `null`, which suits `()` and `Option`; for
                // structs with only optional fields an empty object is tried too.
                Poll::Ready(Ok(Ok(value))) => decode(value),
                Poll::Ready(Ok(Err(message))) => Err(Error::Failed(message)),
                Poll::Ready(Err(_)) => Err(Error::Closed),
            },
            RequestState::Failed(error) => Err(error.take().unwrap_or(Error::Closed)),
            RequestState::Done => Err(Error::Closed),
        };
        this.state = RequestState::Done;
        this.forget = None;
        Poll::Ready(result)
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    if value.is_null() {
        if let Ok(v) = serde_json::from_value(Value::Null) {
            return Ok(v);
        }
        return serde_json::from_value(Value::Object(Map::new())).map_err(Error::Decode);
    }
    serde_json::from_value(value).map_err(Error::Decode)
}

impl<T> Drop for Request<T> {
    fn drop(&mut self) {
        if let Some((client, seq)) = self.forget.take() {
            client.forget(seq);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    /// A tiny adapter on the other end of two pipes: answers "echo" with its
    /// arguments, "fail" with an error, never answers "hang", and on "poke" sends an
    /// event and a reverse request; records what it received.
    fn fake_adapter() -> (Client, mpsc::Receiver<Incoming>, Arc<Mutex<Vec<Value>>>) {
        let (client_read, adapter_write) = std::io::pipe().unwrap();
        let (adapter_read, client_write) = std::io::pipe().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(adapter_read);
            let mut out = adapter_write;
            let mut seq = 100;
            let mut send = |out: &mut std::io::PipeWriter, mut m: Value| {
                seq += 1;
                m["seq"] = json!(seq);
                write_message(out, m.to_string().as_bytes()).unwrap();
            };
            while let Ok(Some(body)) = read_message(&mut reader) {
                let msg: Value = serde_json::from_slice(&body).unwrap();
                log.lock().unwrap().push(msg.clone());
                let rs = msg["seq"].clone();
                match msg["command"].as_str() {
                    Some("echo") => send(
                        &mut out,
                        json!({"type":"response","request_seq":rs,"success":true,"command":"echo","body":msg["arguments"]}),
                    ),
                    Some("fail") => send(
                        &mut out,
                        json!({"type":"response","request_seq":rs,"success":false,"command":"fail","message":"short",
                            "body":{"error":{"id":1,"format":"Could not find {file} ({missing})","variables":{"file":"a.py"}}}}),
                    ),
                    Some("bare") => send(
                        &mut out,
                        json!({"type":"response","request_seq":rs,"success":true,"command":"bare"}),
                    ),
                    Some("poke") => {
                        send(
                            &mut out,
                            json!({"type":"event","event":"output","body":{"output":"hi\n"}}),
                        );
                        send(
                            &mut out,
                            json!({"type":"request","command":"runInTerminal","arguments":{"args":["x"]}}),
                        );
                        send(
                            &mut out,
                            json!({"type":"response","request_seq":rs,"success":true,"command":"poke"}),
                        );
                    }
                    _ => {}
                }
            }
        });
        let (client, incoming) = Client::start(client_read, client_write).unwrap();
        (client, incoming, seen)
    }

    #[test]
    fn requests_get_their_own_answers() {
        let (client, _incoming, seen) = fake_adapter();
        let a = client.request_raw::<Value>("echo", json!({"n": 1}));
        let b = client.request_raw::<Value>("echo", json!({"n": 2}));
        let c = client.request_raw::<Value>("fail", Value::Null);
        futures::executor::block_on(async {
            assert_eq!(b.await.unwrap(), json!({"n": 2}));
            assert_eq!(a.await.unwrap(), json!({"n": 1}));
            match c.await {
                Err(Error::Failed(m)) => assert_eq!(m, "Could not find a.py ({missing})"),
                other => panic!("{other:?}"),
            }
        });
        // No body decodes as an empty object or unit.
        let d = client.request_raw::<()>("bare", Value::Null);
        futures::executor::block_on(d).unwrap();
        // A body of the wrong shape is a decode error, not a panic.
        let e = client.request_raw::<Vec<String>>("echo", json!({"n": 3}));
        assert!(matches!(
            futures::executor::block_on(e),
            Err(Error::Decode(_))
        ));
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .all(|m| m["type"] == "request" && m["seq"].is_i64())
        );
    }

    #[test]
    fn events_and_reverse_requests_reach_the_ui() {
        let (client, mut incoming, seen) = fake_adapter();
        futures::executor::block_on(client.request_raw::<Value>("poke", Value::Null)).unwrap();
        let first = futures::executor::block_on(incoming.next()).unwrap();
        assert!(matches!(first, Incoming::Event { ref event, .. } if event == "output"));
        let Some(Incoming::Request { seq, command, .. }) =
            futures::executor::block_on(incoming.next())
        else {
            panic!()
        };
        assert_eq!(command, "runInTerminal");
        client
            .respond(seq, &command, Ok(json!({"processId": 5})))
            .unwrap();
        // A round trip so the answer has certainly arrived.
        futures::executor::block_on(client.request_raw::<Value>("echo", Value::Null)).unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|m| m["type"] == "response"
            && m["request_seq"] == seq
            && m["success"] == true
            && m["body"]["processId"] == 5));
    }

    #[test]
    fn dropped_requests_are_forgotten() {
        let (client, _incoming, _) = fake_adapter();
        drop(client.request_raw::<Value>("hang", Value::Null));
        assert!(client.inner.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn an_adapter_that_exits_fails_waiting_requests() {
        let (client_read, adapter_write) = std::io::pipe().unwrap();
        let (_adapter_read, client_write) = std::io::pipe().unwrap();
        let (client, mut incoming) = Client::start(client_read, client_write).unwrap();
        let waiting = client.request_raw::<Value>("hang", Value::Null);
        drop(adapter_write);
        assert!(matches!(
            futures::executor::block_on(waiting),
            Err(Error::Closed)
        ));
        assert!(matches!(
            futures::executor::block_on(incoming.next()),
            Some(Incoming::Closed { .. })
        ));
        assert!(client.is_closed());
    }

    #[test]
    fn error_formats_fill_known_variables_once() {
        let vars = json!({"a": "{b}", "b": "x"});
        assert_eq!(
            fill_variables("{a}-{b}-{c}-{", vars.as_object()),
            "{b}-x-{c}-{"
        );
    }
}
