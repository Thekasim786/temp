//! Endpoints, keys, and streaming a request over HTTP.
//!
//! Each request runs on a thread of its own (blocking HTTP, like the language
//! server and debugger clients), sending events through a bounded channel. The
//! caller cancels by setting its [`Cancel`] or by dropping the receiver; the thread
//! stops at the next chunk, or when the read times out if the server goes silent.

use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::SinkExt;
use futures::channel::mpsc;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use url::{Host, Url};

use crate::anthropic::{self, AnthropicDecoder};
use crate::decode::Decoder;
use crate::error::{ErrorKind, ProviderError};
use crate::openai_compat::{self, OpenAiCompatDecoder};
use crate::retry::parse_retry_after;
use crate::sse::SseParser;
use crate::types::{ChatRequest, StreamEvent};

/// Events not yet taken by the caller before the stream waits for it.
const CHANNEL_SIZE: usize = 256;
/// Largest whole response accepted.
const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;
/// Largest error body read.
const MAX_ERROR_BYTES: u64 = 64 * 1024;
/// Longest key accepted.
const MAX_KEY_BYTES: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Until the response's headers arrive (a large prompt on a slow local model takes a
/// while).
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(300);
/// Longest silence while streaming.
const READ_TIMEOUT: Duration = Duration::from_secs(300);

/// The protocol an endpoint speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    /// Anthropic's Messages API.
    Anthropic,
    /// The OpenAI-compatible Chat Completions API (OpenRouter, DeepSeek, Ollama, ...).
    OpenAiCompatible,
}

/// An API key. It is never printed (`Debug` hides it) and only ever leaves the
/// program in the header of a request to the endpoint it was given for.
#[derive(Clone)]
pub struct ApiKey(String);

impl ApiKey {
    /// A key, refused if it is empty, too long or holds characters no key has
    /// (which could also inject header lines).
    pub fn new(key: &str) -> Result<Self, ProviderError> {
        let key = key.trim();
        if key.is_empty() || key.len() > MAX_KEY_BYTES {
            return Err(ProviderError::new(
                ErrorKind::InvalidConfig,
                "The API key is empty or too long.",
            ));
        }
        if !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ProviderError::new(
                ErrorKind::InvalidConfig,
                "The API key holds spaces or characters that are not in API keys.",
            ));
        }
        Ok(Self(key.to_owned()))
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(hidden)")
    }
}

/// Where requests go, how, and with which key.
#[derive(Clone, Debug)]
pub struct Endpoint {
    kind: ProviderKind,
    /// The validated base URL, without a trailing `/`.
    base: String,
    key: Option<ApiKey>,
    agent: Agent,
}

/// The HTTP agent (shared connection pool), kept out of `Debug`.
#[derive(Clone)]
struct Agent(ureq::Agent);

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Agent")
    }
}

impl Endpoint {
    /// An endpoint at `base_url`: `https`, or plain `http` only on this machine (a
    /// local model server), with no user name, password, query or fragment. An
    /// Anthropic endpoint needs a key; an OpenAI-compatible one may not (Ollama).
    pub fn new(
        kind: ProviderKind,
        base_url: &str,
        key: Option<ApiKey>,
    ) -> Result<Self, ProviderError> {
        let base = validate_base_url(base_url)?;
        if kind == ProviderKind::Anthropic && key.is_none() {
            return Err(ProviderError::new(
                ErrorKind::InvalidConfig,
                "Anthropic needs an API key.",
            ));
        }
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            // Post-quantum key exchange (X25519MLKEM768) first.
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            // Error statuses are read like any response, for their messages.
            .http_status_as_error(false)
            // A redirect could carry the key to another host.
            .max_redirects(0)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .timeout_per_read(Some(READ_TIMEOUT))
            .user_agent(concat!("knurl/", env!("CARGO_PKG_VERSION")))
            .build();
        Ok(Self {
            kind,
            base,
            key,
            agent: Agent(config.into()),
        })
    }

    pub fn kind(&self) -> ProviderKind {
        self.kind
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub(crate) fn key(&self) -> Option<&str> {
        self.key.as_ref().map(|key| key.0.as_str())
    }

    pub(crate) fn http(&self) -> &ureq::Agent {
        &self.agent.0
    }

    fn url(&self) -> String {
        match self.kind {
            ProviderKind::Anthropic => format!("{}/v1/messages", self.base),
            ProviderKind::OpenAiCompatible => format!("{}/chat/completions", self.base),
        }
    }
}

fn validate_base_url(text: &str) -> Result<String, ProviderError> {
    let invalid = |why: &str| {
        ProviderError::new(ErrorKind::InvalidConfig, format!("The endpoint URL {why}."))
    };
    let url = Url::parse(text.trim()).map_err(|_| invalid("is not a valid URL"))?;
    let local = match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err(invalid("has no host")),
    };
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => {
            return Err(invalid(
                "must use https (plain http is only allowed on this machine)",
            ));
        }
        _ => return Err(invalid("must start with https://")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "must not hold a user name or password (the key goes in its own field)",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("must not have a query or fragment"));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Stops a request. Clones share the flag.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// The flag itself, for work that checks a plain `AtomicBool` (searches, tools).
    pub fn flag(&self) -> &AtomicBool {
        &self.0
    }
}

/// What a streamed request delivers: events, ending after `Done` or with one error.
pub type EventStream = mpsc::Receiver<Result<StreamEvent, ProviderError>>;

/// Sends `request` to `endpoint` and streams the response.
pub fn stream(endpoint: &Endpoint, request: ChatRequest, cancel: Cancel) -> EventStream {
    let (mut tx, rx) = mpsc::channel(CHANNEL_SIZE);
    let endpoint = endpoint.clone();
    let mut fail = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("provider-stream".into())
        .spawn(move || {
            if let Err(error) = run(&endpoint, &request, &cancel, &mut tx) {
                send(&mut tx, Err(error));
            }
        });
    if let Err(e) = spawned {
        send(
            &mut fail,
            Err(ProviderError::new(
                ErrorKind::Network,
                format!("Could not start the request: {e}"),
            )),
        );
    }
    rx
}

/// Sends one item, waiting while the channel is full; `false` once the receiver is
/// gone.
fn send(
    tx: &mut mpsc::Sender<Result<StreamEvent, ProviderError>>,
    item: Result<StreamEvent, ProviderError>,
) -> bool {
    futures::executor::block_on(tx.send(item)).is_ok()
}

fn run(
    endpoint: &Endpoint,
    request: &ChatRequest,
    cancel: &Cancel,
    tx: &mut mpsc::Sender<Result<StreamEvent, ProviderError>>,
) -> Result<(), ProviderError> {
    let cancelled = || ProviderError::new(ErrorKind::Cancelled, "Cancelled.");
    let (body, mut decoder): (_, Box<dyn Decoder>) = match endpoint.kind {
        ProviderKind::Anthropic => (
            anthropic::request_body(request),
            Box::new(AnthropicDecoder::default()),
        ),
        ProviderKind::OpenAiCompatible => (
            openai_compat::request_body(request),
            Box::new(OpenAiCompatDecoder::default()),
        ),
    };
    let mut http = endpoint
        .agent
        .0
        .post(endpoint.url())
        .header("content-type", "application/json")
        .header("accept", "text/event-stream");
    http = match (endpoint.kind, &endpoint.key) {
        (ProviderKind::Anthropic, Some(key)) => http
            .header("x-api-key", &key.0)
            .header("anthropic-version", anthropic::API_VERSION),
        (ProviderKind::OpenAiCompatible, Some(key)) => {
            http.header("authorization", format!("Bearer {}", key.0))
        }
        (_, None) => http,
    };
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let response = http.send(body.to_string()).map_err(|e| {
        ProviderError::new(
            ErrorKind::Network,
            format!("Could not reach {}: {e}", endpoint.base),
        )
    })?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let mut text = String::new();
        // A body that cannot be read still leaves the status to report.
        let _ = response
            .into_body()
            .into_with_config()
            .limit(MAX_ERROR_BYTES)
            .reader()
            .read_to_string(&mut text);
        return Err(ProviderError::from_status(status, &text, retry_after));
    }
    let mut reader = response
        .into_body()
        .into_with_config()
        .limit(MAX_STREAM_BYTES)
        .reader();
    let mut parser = SseParser::default();
    let mut buf = vec![0u8; 16 * 1024];
    let mut events = Vec::new();
    let mut out = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let n = reader.read(&mut buf).map_err(|e| {
            if cancel.is_cancelled() {
                cancelled()
            } else {
                ProviderError::new(
                    ErrorKind::Network,
                    format!("The connection failed while streaming: {e}"),
                )
            }
        })?;
        if n == 0 {
            break;
        }
        parser.feed(&buf[..n], &mut events)?;
        for event in events.drain(..) {
            decoder.event(event, &mut out)?;
        }
        for event in out.drain(..) {
            if !send(tx, Ok(event)) {
                return Ok(()); // the caller stopped listening
            }
        }
    }
    decoder.finish(&mut out)?;
    for event in out.drain(..) {
        if !send(tx, Ok(event)) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use futures::executor::block_on_stream;

    use crate::types::{Message, StopReason, Usage};

    #[test]
    fn endpoint_urls_are_checked() {
        let ok = |url| validate_base_url(url).unwrap();
        assert_eq!(
            ok("https://openrouter.ai/api/v1/"),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(ok("http://localhost:11434/v1"), "http://localhost:11434/v1");
        assert_eq!(ok("http://127.0.0.1:1234/v1"), "http://127.0.0.1:1234/v1");
        assert_eq!(ok("http://[::1]:8080"), "http://[::1]:8080");
        for bad in [
            "http://example.com/v1",
            "ftp://example.com",
            "https://user:pass@example.com",
            "https://example.com/v1?key=abc",
            "https://example.com/#x",
            "not a url",
            "http://localhost.evil.com/v1",
        ] {
            assert_eq!(
                validate_base_url(bad).unwrap_err().kind,
                ErrorKind::InvalidConfig,
                "{bad}"
            );
        }
    }

    #[test]
    fn keys_are_checked_and_never_printed() {
        assert!(ApiKey::new("sk-abc\r\nx-evil: 1").is_err());
        assert!(ApiKey::new("sk abc").is_err());
        assert!(ApiKey::new("  ").is_err());
        let key = ApiKey::new(" sk-ant-secret ").unwrap();
        assert_eq!(key.0, "sk-ant-secret");
        let endpoint = Endpoint::new(
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
            Some(key),
        )
        .unwrap();
        assert!(!format!("{endpoint:?}").contains("secret"));
        assert!(Endpoint::new(ProviderKind::Anthropic, "https://api.anthropic.com", None).is_err());
    }

    /// Serves one HTTP response on a local port and returns the base URL and the
    /// request it received (head and body).
    fn serve_once(response: String) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "http://127.0.0.1:{}/v1",
            listener.local_addr().unwrap().port()
        );
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = reader.into_inner();
            stream.write_all(response.as_bytes()).unwrap();
            head + &String::from_utf8(body).unwrap()
        });
        (base, handle)
    }

    fn request() -> ChatRequest {
        ChatRequest {
            model: "local-model".into(),
            system: String::new(),
            messages: vec![Message::user("Hi")],
            tools: Vec::new(),
            max_tokens: 64,
            temperature: None,
        }
    }

    #[test]
    fn a_response_is_streamed_from_a_server() {
        let sse = [
            r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
            "data: [DONE]",
        ]
        .map(|l| format!("{l}\n\n"))
        .concat();
        let (base, server) = serve_once(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse}"
        ));
        let key = ApiKey::new("sk-local").unwrap();
        let endpoint = Endpoint::new(ProviderKind::OpenAiCompatible, &base, Some(key)).unwrap();
        let events: Vec<_> = block_on_stream(stream(&endpoint, request(), Cancel::default()))
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta("Hel".into()),
                StreamEvent::TextDelta("lo".into()),
                StreamEvent::Usage(Usage {
                    input_tokens: 5,
                    output_tokens: 2,
                    ..Usage::default()
                }),
                StreamEvent::Done(StopReason::EndTurn),
            ]
        );
        let received = server.join().unwrap().to_ascii_lowercase();
        assert!(received.starts_with("post /v1/chat/completions "));
        assert!(received.contains("authorization: bearer sk-local"));
        assert!(received.contains(r#""model":"local-model""#));
    }

    #[test]
    fn an_error_status_is_reported_with_its_wait() {
        let body = r#"{"error":{"message":"Slow down"}}"#;
        let (base, server) = serve_once(format!(
            "HTTP/1.1 429 Too Many Requests\r\nretry-after: 3\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ));
        let endpoint = Endpoint::new(ProviderKind::OpenAiCompatible, &base, None).unwrap();
        let results: Vec<_> =
            block_on_stream(stream(&endpoint, request(), Cancel::default())).collect();
        server.join().unwrap();
        let [Err(error)] = results.as_slice() else {
            panic!("expected one error, got {results:?}");
        };
        assert_eq!(error.kind, ErrorKind::RateLimited);
        assert_eq!(error.retry_after, Some(Duration::from_secs(3)));
        assert_eq!(error.message, "HTTP 429: Slow down");
    }

    #[test]
    fn a_cancelled_request_is_not_sent() {
        let endpoint = Endpoint::new(
            ProviderKind::OpenAiCompatible,
            "http://127.0.0.1:9/v1",
            None,
        )
        .unwrap();
        let cancel = Cancel::default();
        cancel.cancel();
        let results: Vec<_> = block_on_stream(stream(&endpoint, request(), cancel)).collect();
        assert!(matches!(results.as_slice(), [Err(e)] if e.kind == ErrorKind::Cancelled));
    }

    /// TLS to a real provider through the platform verifier: a request without a key
    /// must be refused as unauthorized (which needs a completed handshake). Needs the
    /// network, so it runs only when asked: `cargo test -p agent-providers -- --ignored`.
    #[test]
    #[ignore]
    fn tls_reaches_a_real_provider() {
        let endpoint = Endpoint::new(
            ProviderKind::OpenAiCompatible,
            "https://openrouter.ai/api/v1",
            None,
        )
        .unwrap();
        let results: Vec<_> =
            block_on_stream(stream(&endpoint, request(), Cancel::default())).collect();
        assert!(
            matches!(results.as_slice(), [Err(e)] if e.kind == ErrorKind::Auth),
            "{results:?}"
        );
    }
}
