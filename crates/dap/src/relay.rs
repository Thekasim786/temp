//! An adapter reached through messages passed on by someone else, not over a pipe or a
//! port: VS Code's inline adapters, which run inside the extension host.
//!
//! The session talks to it with the same [`Client`] as to any other adapter. What the
//! client writes is cut into messages and handed to `forward`; what the adapter says is
//! [`Relay::feed`]ed in. Both ways are bounded: a message larger than
//! [`MAX_RELAYED_BYTES`] or more than [`MAX_QUEUED`] waiting ends the connection, as a
//! hung adapter would.

use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};

use serde_json::Value;

use crate::adapter::Connection;
use crate::client::Client;

/// Largest message passed either way.
pub const MAX_RELAYED_BYTES: usize = 8 * 1024 * 1024;
/// Messages from the adapter waiting to be read.
pub const MAX_QUEUED: usize = 1024;

/// Where an inline adapter's messages go in.
pub struct Relay {
    tx: SyncSender<Vec<u8>>,
}

impl Relay {
    /// Passes one message of the adapter to the session. `false` if it was too large or
    /// the session is not reading (the caller then drops the relay, which ends it).
    pub fn feed(&self, message: &Value) -> bool {
        let Ok(body) = serde_json::to_vec(message) else {
            return false;
        };
        if body.len() > MAX_RELAYED_BYTES {
            return false;
        }
        match self.tx.try_send(body) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
        }
    }
}

/// A connection to an adapter whose messages `forward` carries; it returns `false` once
/// they can't be carried any more. Dropping the [`Relay`] ends the connection.
pub fn relay(
    name: &str,
    adapter_id: &str,
    forward: impl FnMut(Value) -> bool + Send + 'static,
) -> Result<(Connection, Relay), String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(MAX_QUEUED);
    let reader = Incoming {
        rx,
        pending: Vec::new(),
        at: 0,
    };
    let writer = Outgoing {
        buffer: Vec::new(),
        forward,
    };
    let (client, incoming) = Client::start(reader, writer)
        .map_err(|e| format!("Could not talk to the debug adapter: {e}"))?;
    let connection = Connection {
        client,
        incoming,
        process: None,
        adapter_id: adapter_id.to_owned(),
        name: name.to_owned(),
        port: None,
    };
    Ok((connection, Relay { tx }))
}

/// The adapter's messages, framed as if they came over a pipe.
struct Incoming {
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    at: usize,
}

impl Read for Incoming {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.pending.len() {
            let Ok(body) = self.rx.recv() else {
                // The relay is gone: the end of the stream.
                return Ok(0);
            };
            self.pending = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
            self.pending.extend_from_slice(&body);
            self.at = 0;
        }
        let n = buf.len().min(self.pending.len() - self.at);
        buf[..n].copy_from_slice(&self.pending[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// What the client writes, cut into messages for `forward`.
struct Outgoing<F> {
    buffer: Vec<u8>,
    forward: F,
}

impl<F: FnMut(Value) -> bool> Write for Outgoing<F> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let broken = |why: &str| std::io::Error::new(std::io::ErrorKind::BrokenPipe, why);
        if self.buffer.len() + data.len() > MAX_RELAYED_BYTES + 64 {
            return Err(broken("a message for the debug adapter is too large"));
        }
        self.buffer.extend_from_slice(data);
        while let Some(end) = self.buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&self.buffer[..end]);
            let length = (header.lines())
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .and_then(|n| n.trim().parse::<usize>().ok())
                .ok_or_else(|| broken("a message without its length"))?;
            let start = end + 4;
            if self.buffer.len() < start + length {
                break;
            }
            let message = serde_json::from_slice(&self.buffer[start..start + length])
                .map_err(|_| broken("a message that is not JSON"))?;
            self.buffer.drain(..start + length);
            if !(self.forward)(message) {
                return Err(broken("the debug adapter is gone"));
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Incoming as Message;
    use futures::StreamExt;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn messages_go_both_ways() {
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let log = sent.clone();
        let (connection, relay) = relay("inline", "mock", move |message| {
            log.lock().unwrap().push(message);
            true
        })
        .unwrap();
        let Connection {
            client,
            mut incoming,
            ..
        } = connection;
        let answer = client.request_raw::<Value>("evaluate", json!({"expression": "1"}));
        // The request reaches the other side whole.
        let seq = loop {
            if let Some(m) = sent.lock().unwrap().first() {
                break m["seq"].clone();
            }
            std::thread::yield_now();
        };
        assert_eq!(sent.lock().unwrap()[0]["command"], "evaluate");
        assert!(relay.feed(&json!({"seq": 1, "type": "event", "event": "output", "body": {}})));
        assert!(
            relay.feed(&json!({"seq": 2, "type": "response", "request_seq": seq,
            "success": true, "command": "evaluate", "body": {"result": "1"}}))
        );
        let body = futures::executor::block_on(answer).unwrap();
        assert_eq!(body["result"], "1");
        let event = futures::executor::block_on(incoming.next());
        assert!(matches!(event, Some(Message::Event { ref event, .. }) if event == "output"));
        // Too large to pass.
        let large = json!({"x": "a".repeat(MAX_RELAYED_BYTES)});
        assert!(!relay.feed(&large));
        // Gone: the session hears that the connection ended.
        drop(relay);
        assert!(matches!(
            futures::executor::block_on(incoming.next()),
            Some(Message::Closed { .. })
        ));
    }

    #[test]
    fn a_side_that_stops_carrying_ends_the_connection() {
        let (connection, _relay) = relay("inline", "mock", |_| false).unwrap();
        let first = connection
            .client
            .request_raw::<Value>("threads", Value::Null);
        assert!(futures::executor::block_on(first).is_err());
        // The writer saw it fail and closed the client.
        let started = std::time::Instant::now();
        while !connection.client.is_closed() {
            assert!(started.elapsed().as_secs() < 5);
            std::thread::yield_now();
        }
    }

    #[test]
    fn pieces_of_messages_are_put_together() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let log = got.clone();
        let mut out = Outgoing {
            buffer: Vec::new(),
            forward: move |m| {
                log.lock().unwrap().push(m);
                true
            },
        };
        let body = br#"{"a":1}"#;
        let framed = [
            format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes(),
            body,
        ]
        .concat();
        for byte in framed.iter().chain(framed.iter()) {
            out.write_all(std::slice::from_ref(byte)).unwrap();
        }
        assert_eq!(*got.lock().unwrap(), [json!({"a": 1}), json!({"a": 1})]);
        assert!(out.write_all(b"Content-Length: x\r\n\r\n").is_err());
    }
}
