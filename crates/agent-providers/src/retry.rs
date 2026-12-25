//! When to send a failed request again, and how long to wait first.
//!
//! Only failures that may pass are retried (see [`ProviderError::is_retryable`]),
//! at most [`MAX_RETRIES`] times, with exponential backoff and jitter, honouring the
//! server's `retry-after` when it gives one. Retrying is the caller's decision: a
//! request whose stream already delivered output must be redone as a whole.

use std::time::Duration;

use crate::error::ProviderError;

/// Retries after the first attempt.
pub const MAX_RETRIES: u32 = 4;
const BASE: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Longest `retry-after` honoured; a longer one is reported instead of waited out.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long to wait before retry number `retry` (0 for the first) after `error`, or
/// `None` to give up. `jitter` is a random number in `0.0..1.0`.
pub fn delay(error: &ProviderError, retry: u32, jitter: f64) -> Option<Duration> {
    if !error.is_retryable() || retry >= MAX_RETRIES {
        return None;
    }
    if let Some(after) = error.retry_after {
        return (after <= MAX_RETRY_AFTER).then_some(after);
    }
    let backoff = BASE.saturating_mul(1 << retry.min(16)).min(MAX_BACKOFF);
    // Between 75% and 125% of the backoff, so clients that failed together do not
    // all come back at once.
    Some(backoff.mul_f64(0.75 + 0.5 * jitter.clamp(0.0, 1.0)))
}

/// Seconds from a `retry-after` header (the HTTP-date form is not used by model
/// providers and is ignored).
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn backoff_grows_with_jitter_and_stops() {
        let busy = ProviderError::new(ErrorKind::Overloaded, "");
        assert_eq!(delay(&busy, 0, 0.5), Some(Duration::from_secs(1)));
        assert_eq!(delay(&busy, 2, 0.5), Some(Duration::from_secs(4)));
        assert_eq!(delay(&busy, 2, 0.0), Some(Duration::from_secs(3)));
        assert_eq!(delay(&busy, 2, 1.0), Some(Duration::from_secs(5)));
        assert_eq!(delay(&busy, MAX_RETRIES, 0.5), None);
        assert_eq!(
            delay(&ProviderError::new(ErrorKind::Auth, ""), 0, 0.5),
            None
        );
    }

    #[test]
    fn the_servers_wait_is_honoured_up_to_a_limit() {
        let mut limited = ProviderError::new(ErrorKind::RateLimited, "");
        limited.retry_after = parse_retry_after(" 7 ");
        assert_eq!(delay(&limited, 0, 0.9), Some(Duration::from_secs(7)));
        limited.retry_after = parse_retry_after("3600");
        assert_eq!(delay(&limited, 0, 0.9), None);
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
    }
}
