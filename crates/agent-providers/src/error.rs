//! Provider failures, sorted by what the caller should do about them.

use std::fmt;
use std::time::Duration;

/// Longest server message kept in an error (server text is untrusted and may be
/// large).
const MAX_MESSAGE_CHARS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The key is missing, wrong or not allowed to use this model.
    Auth,
    /// Too many requests: wait (`retry_after` when the server said how long).
    RateLimited,
    /// The provider is busy.
    Overloaded,
    /// The provider failed (5xx).
    Server,
    /// The request was refused as invalid; sending it again will not help.
    BadRequest,
    /// The request does not fit the model's context window: compact and try again.
    ContextOverflow,
    /// Connecting, sending or receiving failed.
    Network,
    /// The stream ended before the response was complete.
    Incomplete,
    /// The provider sent something this layer cannot read.
    Protocol,
    /// The endpoint or key is not usable as configured.
    InvalidConfig,
    /// The caller cancelled.
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub message: String,
    /// How long the server asked us to wait, if it said.
    pub retry_after: Option<Duration>,
}

impl ProviderError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: clean(&message.into()),
            retry_after: None,
        }
    }

    /// Whether sending the same request again may succeed: rate limits, busy or
    /// failing providers, network failures and cut-off streams. Never a refusal,
    /// a bad request or a content filter.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            ErrorKind::RateLimited
                | ErrorKind::Overloaded
                | ErrorKind::Server
                | ErrorKind::Network
                | ErrorKind::Incomplete
        )
    }

    /// The error for an HTTP response that was not a success, from its status and
    /// body (the body's own error message is used when it has one).
    pub fn from_status(status: u16, body: &str, retry_after: Option<Duration>) -> Self {
        let message = server_message(body);
        let kind = kind_for_status(status, &message);
        let message = if message.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {message}")
        };
        Self {
            retry_after,
            ..Self::new(kind, message)
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

/// What an HTTP status (or the code in an error event) means, given the server's
/// message (which tells a too-long prompt from other bad requests).
pub(crate) fn kind_for_status(status: u16, message: &str) -> ErrorKind {
    let lower = message.to_ascii_lowercase();
    let overflow = [
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "context window",
        "too many tokens",
    ]
    .iter()
    .any(|p| lower.contains(p));
    match status {
        401 | 403 => ErrorKind::Auth,
        429 => ErrorKind::RateLimited,
        503 | 529 => ErrorKind::Overloaded,
        400 | 413 | 422 if overflow => ErrorKind::ContextOverflow,
        500..=599 => ErrorKind::Server,
        408 => ErrorKind::Network,
        _ => ErrorKind::BadRequest,
    }
}

/// The `error.message` of a JSON error body (the shape every provider uses), else
/// the body itself.
fn server_message(body: &str) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let from_json = parsed.as_ref().and_then(|v| {
        let error = v.get("error")?;
        error
            .get("message")
            .and_then(|m| m.as_str())
            .or_else(|| error.as_str())
            .map(str::to_owned)
    });
    from_json.unwrap_or_else(|| body.trim().to_owned())
}

/// Server text made safe to show: one line, no control characters, bounded.
fn clean(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_MESSAGE_CHARS)
        .collect();
    if text.chars().nth(MAX_MESSAGE_CHARS).is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_are_sorted_by_what_to_do() {
        let kind = |status, body| ProviderError::from_status(status, body, None).kind;
        assert_eq!(kind(401, ""), ErrorKind::Auth);
        assert_eq!(kind(429, ""), ErrorKind::RateLimited);
        assert_eq!(kind(529, ""), ErrorKind::Overloaded);
        assert_eq!(kind(502, ""), ErrorKind::Server);
        assert_eq!(kind(404, ""), ErrorKind::BadRequest);
        let overflow = r#"{"error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#;
        assert_eq!(kind(400, overflow), ErrorKind::ContextOverflow);
        let openai = r#"{"error":{"message":"This model's maximum context length is 128000 tokens.","code":"context_length_exceeded"}}"#;
        assert_eq!(kind(400, openai), ErrorKind::ContextOverflow);
        assert_eq!(
            kind(400, r#"{"error":{"message":"bad"}}"#),
            ErrorKind::BadRequest
        );
    }

    #[test]
    fn only_passing_failures_are_retried() {
        let retryable = |kind| ProviderError::new(kind, "").is_retryable();
        assert!(retryable(ErrorKind::RateLimited));
        assert!(retryable(ErrorKind::Incomplete));
        assert!(!retryable(ErrorKind::Auth));
        assert!(!retryable(ErrorKind::BadRequest));
        assert!(!retryable(ErrorKind::ContextOverflow));
        assert!(!retryable(ErrorKind::Cancelled));
    }

    #[test]
    fn server_messages_are_one_bounded_line() {
        let body = format!(
            r#"{{"error":{{"message":"line one\nline two {}"}}}}"#,
            "x".repeat(900)
        );
        let err = ProviderError::from_status(500, &body, None);
        assert!(err.message.starts_with("HTTP 500: line one line two"));
        assert!(!err.message.contains('\n'));
        assert!(err.message.chars().count() <= MAX_MESSAGE_CHARS + 1);
        assert_eq!(
            ProviderError::from_status(500, "  oops \r\n", None).message,
            "HTTP 500: oops"
        );
        assert_eq!(
            ProviderError::from_status(500, "", None).message,
            "HTTP 500"
        );
    }
}
