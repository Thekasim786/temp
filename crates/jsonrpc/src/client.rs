//! JSON-RPC 2.0 over a server's input and output.
//!
//! Two threads per server: a writer that drains a bounded queue into the server's
//! input (so the UI never blocks on a full pipe) and a reader that parses messages,
//! completes pending requests, answers trivial server requests itself, and forwards
//! notifications and the remaining server requests through a bounded channel (a server
//! that floods us is slowed down rather than buffered without limit).
//!
//! Requests are futures. Dropping one before it completes forgets it and, where the
//! protocol has a way to (LSP's `$/cancelRequest`), cancels it on the server. Results
//! are decoded where the future is polled, so large responses can be awaited on a
//! background thread.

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
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::transport::Framing;

/// Messages waiting to be written before the server is considered hung.
const MAX_QUEUED_OUT: usize = 4096;
/// Incoming notifications and requests waiting for the UI.
const INCOMING_BOUND: usize = 1024;
/// Requests waiting for an answer at once.
const MAX_PENDING: usize = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResponseError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ResponseError {
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const REQUEST_CANCELLED: i64 = -32800;
    pub const CONTENT_MODIFIED: i64 = -32801;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// The connection is closed (the server exited or was stopped).
    Closed,
    /// Too many requests are already waiting for this server.
    Busy,
    /// The server answered with an error.
    Server(ResponseError),
    /// The answer did not have the expected shape.
    Decode(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Closed => write!(f, "the server is not running"),
            Error::Busy => write!(f, "the server is not answering"),
            Error::Server(e) => write!(f, "{}", e.message),
            Error::Decode(e) => write!(f, "the server sent an unexpected reply: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A message from the server for the UI.
#[derive(Debug)]
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    /// A request the UI must answer with [`Client::respond`].
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// The connection ended; nothing more will come.
    Closed {
        error: Option<String>,
    },
}

/// An answer to a request: its result or an error.
pub type Reply = Result<Value, ResponseError>;

/// What differs between the protocols spoken over this client.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub framing: Framing,
    /// The notification that cancels a request whose future was dropped, with the
    /// request's `id` as its only parameter (`$/cancelRequest` in LSP). `None` when the
    /// protocol has none: the request is then only forgotten.
    pub cancel_method: Option<&'static str>,
    /// Requests from the server answered by the reader thread without involving the
    /// UI; `None` passes the request on.
    pub answer: fn(&str) -> Option<Reply>,
    /// Prefix of the two threads' names, for debuggers and crash reports.
    pub thread_name: &'static str,
}

/// Passes every server request on to the UI.
pub fn answer_none(_method: &str) -> Option<Reply> {
    None
}

struct Inner {
    out: SyncSender<Vec<u8>>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Reply>>>,
    next_id: AtomicI64,
    closed: AtomicBool,
    cancel_method: Option<&'static str>,
}

impl Inner {
    fn send(&self, message: &Value) -> Result<(), Error> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let body = serde_json::to_vec(message).map_err(Error::Decode)?;
        match self.out.try_send(body) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                // The server stopped reading its input: treat it as hung.
                self.close();
                Err(Error::Closed)
            }
            Err(TrySendError::Disconnected(_)) => {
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
}

/// The client end of a connection. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// Starts the reader and writer threads over `reader` (the server's output) and
    /// `writer` (its input). Messages for the UI arrive on the returned receiver.
    pub fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        options: Options,
    ) -> std::io::Result<(Self, mpsc::Receiver<Incoming>)> {
        let (out_tx, out_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_OUT);
        let (in_tx, in_rx) = mpsc::channel(INCOMING_BOUND);
        let inner = Arc::new(Inner {
            out: out_tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            closed: AtomicBool::new(false),
            cancel_method: options.cancel_method,
        });

        let framing = options.framing;
        let writer_inner = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name(format!("{}-writer", options.thread_name))
            .spawn(move || {
                let mut writer = writer;
                while let Ok(body) = out_rx.recv() {
                    if framing.write(&mut writer, &body).is_err() {
                        if let Some(inner) = writer_inner.upgrade() {
                            inner.close();
                        }
                        break;
                    }
                }
                // Dropping the writer closes the server's input: servers exit on that.
            })?;

        let reader_inner = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name(format!("{}-reader", options.thread_name))
            .spawn(move || read_loop(reader, framing, options.answer, reader_inner, in_tx))?;

        Ok((Self { inner }, in_rx))
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Sends request `method`. The returned future resolves to its result decoded as
    /// `T`; dropping it first forgets the request (and cancels it, see [`Options`]).
    pub fn request_raw<T>(&self, method: &str, params: Value) -> Request<T> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let mut state = RequestState::Waiting(rx);
        match self.inner.pending.lock() {
            Ok(mut pending) if pending.len() < MAX_PENDING => {
                pending.insert(id, tx);
            }
            Ok(_) => state = RequestState::Failed(Some(Error::Busy)),
            Err(_) => state = RequestState::Failed(Some(Error::Closed)),
        }
        if matches!(state, RequestState::Waiting(_)) {
            let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            if let Err(err) = self.inner.send(&message) {
                self.forget(id);
                state = RequestState::Failed(Some(err));
            }
        }
        Request {
            id,
            state,
            client: self.clone(),
            _result: PhantomData,
        }
    }

    pub fn notify_raw(&self, method: &str, params: Value) -> Result<(), Error> {
        self.inner
            .send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Answers a request the server sent.
    pub fn respond(&self, id: Value, reply: Result<Value, ResponseError>) -> Result<(), Error> {
        self.inner.send(&response(id, reply))
    }

    /// Marks the connection closed: waiting requests fail and nothing more is sent.
    pub fn close(&self) {
        self.inner.close();
    }

    fn forget(&self, id: i64) {
        if let Ok(mut pending) = self.inner.pending.lock() {
            pending.remove(&id);
        }
    }
}

fn response(id: Value, reply: Reply) -> Value {
    match reply {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
}

fn read_loop(
    reader: impl Read,
    framing: Framing,
    answer: fn(&str) -> Option<Reply>,
    inner: std::sync::Weak<Inner>,
    mut incoming: mpsc::Sender<Incoming>,
) {
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let error = loop {
        let body = match framing.read(&mut reader) {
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
        let method = match message.remove("method") {
            Some(Value::String(m)) => Some(m),
            _ => None,
        };
        let id = message.remove("id");
        let params = message.remove("params").unwrap_or(Value::Null);
        match (method, id) {
            // A response to one of our requests.
            (None, Some(id)) => {
                let Some(id) = id.as_i64() else { continue };
                let reply = match (message.remove("result"), message.remove("error")) {
                    (_, Some(error)) => Err(serde_json::from_value(error).unwrap_or_else(|_| {
                        ResponseError::new(-32603, "malformed error from the server")
                    })),
                    (Some(result), None) => Ok(result),
                    (None, None) => Ok(Value::Null),
                };
                let waiting = inner.pending.lock().ok().and_then(|mut p| p.remove(&id));
                if let Some(tx) = waiting {
                    let _ = tx.send(reply);
                }
            }
            // A request from the server.
            (Some(method), Some(id)) => {
                if let Some(reply) = answer(&method) {
                    let _ = inner.send(&response(id, reply));
                    continue;
                }
                drop(inner);
                if futures::executor::block_on(futures::SinkExt::send(
                    &mut incoming,
                    Incoming::Request { id, method, params },
                ))
                .is_err()
                {
                    return;
                }
            }
            (Some(method), None) => {
                drop(inner);
                if futures::executor::block_on(futures::SinkExt::send(
                    &mut incoming,
                    Incoming::Notification { method, params },
                ))
                .is_err()
                {
                    return;
                }
            }
            (None, None) => {}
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

enum RequestState {
    Waiting(oneshot::Receiver<Reply>),
    Failed(Option<Error>),
    Done,
}

/// A request in flight. Resolves to its decoded result.
pub struct Request<T> {
    id: i64,
    state: RequestState,
    client: Client,
    _result: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Future for Request<T> {
    type Output = Result<T, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let result = match &mut this.state {
            RequestState::Waiting(rx) => match Pin::new(rx).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(Ok(value))) => serde_json::from_value(value).map_err(Error::Decode),
                Poll::Ready(Ok(Err(error))) => Err(Error::Server(error)),
                Poll::Ready(Err(_)) => Err(Error::Closed),
            },
            RequestState::Failed(error) => Err(error.take().unwrap_or(Error::Closed)),
            RequestState::Done => Err(Error::Closed),
        };
        this.state = RequestState::Done;
        Poll::Ready(result)
    }
}

impl<T> Drop for Request<T> {
    fn drop(&mut self) {
        if matches!(self.state, RequestState::Waiting(_)) {
            self.client.forget(self.id);
            if let Some(method) = self.client.inner.cancel_method {
                let _ = self.client.notify_raw(method, json!({ "id": self.id }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{read_message, write_message};
    use futures::StreamExt;

    fn answer_progress(method: &str) -> Option<Reply> {
        (method == "window/workDoneProgress/create").then_some(Ok(Value::Null))
    }

    const TEST: Options = Options {
        framing: Framing::ContentLength,
        cancel_method: Some("$/cancelRequest"),
        answer: answer_progress,
        thread_name: "test",
    };

    /// A tiny server on the other end of two pipes: answers "echo" with its params,
    /// "fail" with an error, never answers "hang", sends a notification and a server
    /// request on "poke", and records what it received.
    fn fake_server() -> (Client, mpsc::Receiver<Incoming>, Arc<Mutex<Vec<Value>>>) {
        let (client_read, server_write) = std::io::pipe().unwrap();
        let (server_read, client_write) = std::io::pipe().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(server_read);
            let mut out = server_write;
            while let Ok(Some(body)) = read_message(&mut reader) {
                let msg: Value = serde_json::from_slice(&body).unwrap();
                log.lock().unwrap().push(msg.clone());
                let id = msg.get("id").cloned();
                let reply = match msg["method"].as_str() {
                    Some("echo") => Some(json!({"jsonrpc":"2.0","id":id,"result":msg["params"]})),
                    Some("fail") => Some(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"nope"}}),
                    ),
                    Some("poke") => {
                        for m in [
                            json!({"jsonrpc":"2.0","method":"window/logMessage","params":{"type":3,"message":"hi"}}),
                            json!({"jsonrpc":"2.0","id":"s1","method":"window/workDoneProgress/create","params":{"token":"t"}}),
                            json!({"jsonrpc":"2.0","id":7,"method":"workspace/configuration","params":{"items":[]}}),
                        ] {
                            write_message(&mut out, m.to_string().as_bytes()).unwrap();
                        }
                        Some(json!({"jsonrpc":"2.0","id":id,"result":null}))
                    }
                    _ => None,
                };
                if let Some(reply) = reply {
                    write_message(&mut out, reply.to_string().as_bytes()).unwrap();
                }
            }
        });
        let (client, incoming) = Client::start(client_read, client_write, TEST).unwrap();
        (client, incoming, seen)
    }

    #[test]
    fn requests_get_their_own_answers() {
        let (client, _incoming, _) = fake_server();
        let a = client.request_raw::<Value>("echo", json!({"n": 1}));
        let b = client.request_raw::<Value>("echo", json!({"n": 2}));
        let c = client.request_raw::<Value>("fail", Value::Null);
        futures::executor::block_on(async {
            assert_eq!(b.await.unwrap(), json!({"n": 2}));
            assert_eq!(a.await.unwrap(), json!({"n": 1}));
            match c.await {
                Err(Error::Server(e)) => assert_eq!(e.message, "nope"),
                other => panic!("{other:?}"),
            }
        });
        // A result of the wrong shape is a decode error, not a panic.
        let d = client.request_raw::<Vec<String>>("echo", json!({"n": 3}));
        assert!(matches!(
            futures::executor::block_on(d),
            Err(Error::Decode(_))
        ));
    }

    #[test]
    fn dropping_a_request_cancels_it_on_the_server() {
        let (client, _incoming, seen) = fake_server();
        let hang = client.request_raw::<Value>("hang", Value::Null);
        let id = hang.id;
        drop(hang);
        // A round trip so the cancel has certainly arrived.
        futures::executor::block_on(client.request_raw::<Value>("echo", Value::Null)).unwrap();
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|m| m["method"] == "$/cancelRequest" && m["params"]["id"] == id)
        );
        assert!(client.inner.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn server_messages_reach_the_ui_and_trivial_requests_are_answered() {
        let (client, mut incoming, seen) = fake_server();
        futures::executor::block_on(client.request_raw::<Value>("poke", Value::Null)).unwrap();
        let first = futures::executor::block_on(incoming.next()).unwrap();
        assert!(
            matches!(first, Incoming::Notification { ref method, .. } if method == "window/logMessage")
        );
        let second = futures::executor::block_on(incoming.next()).unwrap();
        let Incoming::Request { id, method, .. } = second else {
            panic!("{second:?}")
        };
        assert_eq!(method, "workspace/configuration");
        client.respond(id, Ok(json!([]))).unwrap();
        futures::executor::block_on(client.request_raw::<Value>("echo", Value::Null)).unwrap();
        let seen = seen.lock().unwrap();
        // The progress request was answered by the reader thread with its own id.
        assert!(
            seen.iter()
                .any(|m| m["id"] == "s1" && m["result"].is_null())
        );
        assert!(
            seen.iter()
                .any(|m| m["id"] == 7 && m["result"] == json!([]))
        );
    }

    #[test]
    fn a_server_that_exits_fails_waiting_requests() {
        let (client_read, server_write) = std::io::pipe().unwrap();
        let (_server_read, client_write) = std::io::pipe().unwrap();
        let (client, mut incoming) = Client::start(client_read, client_write, TEST).unwrap();
        let waiting = client.request_raw::<Value>("hang", Value::Null);
        drop(server_write);
        assert!(matches!(
            futures::executor::block_on(waiting),
            Err(Error::Closed)
        ));
        assert!(matches!(
            futures::executor::block_on(incoming.next()),
            Some(Incoming::Closed { .. })
        ));
        assert!(client.is_closed());
        assert!(matches!(
            futures::executor::block_on(client.request_raw::<Value>("x", Value::Null)),
            Err(Error::Closed)
        ));
    }

    #[test]
    fn line_framing_without_a_cancel_method() {
        let (client_read, mut server_write) = std::io::pipe().unwrap();
        let (server_read, client_write) = std::io::pipe().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(server_read);
            while let Ok(Some(body)) = Framing::Lines.read(&mut reader) {
                let msg: Value = serde_json::from_slice(&body).unwrap();
                log.lock().unwrap().push(msg.clone());
                if msg["method"] == "echo" {
                    let reply = json!({"jsonrpc":"2.0","id":msg["id"],"result":msg["params"]});
                    Framing::Lines
                        .write(&mut server_write, reply.to_string().as_bytes())
                        .unwrap();
                }
            }
        });
        let options = Options {
            framing: Framing::Lines,
            cancel_method: None,
            answer: answer_none,
            thread_name: "test",
        };
        let (client, _incoming) = Client::start(client_read, client_write, options).unwrap();
        drop(client.request_raw::<Value>("hang", Value::Null));
        let echoed =
            futures::executor::block_on(client.request_raw::<Value>("echo", json!({"a": "b\nc"})));
        assert_eq!(echoed.unwrap(), json!({"a": "b\nc"}));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "no cancel notification: {seen:?}");
        assert!(client.inner.pending.lock().unwrap().is_empty());
    }
}
