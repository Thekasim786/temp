//! What every provider's stream decoder has in common.

use serde_json::Value;

use crate::error::{ErrorKind, ProviderError};
use crate::sse::SseEvent;
use crate::types::StreamEvent;

/// Tool calls accepted in one response.
pub(crate) const MAX_TOOL_CALLS: usize = 128;
/// Largest arguments accepted for one tool call.
pub(crate) const MAX_TOOL_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Turns one provider's events into [`StreamEvent`]s.
pub(crate) trait Decoder: Send {
    /// Reads one event, adding what it completes to `out`.
    fn event(&mut self, event: SseEvent, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError>;

    /// The stream ended: adds what is still owed, or says the response was cut off.
    fn finish(&mut self, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError>;
}

/// A tool call's arguments: a JSON object (nothing at all means no arguments).
pub(crate) fn parse_tool_input(tool: &str, json: &str) -> Result<Value, ProviderError> {
    if json.trim().is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    match serde_json::from_str::<Value>(json) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) => Err(ProviderError::new(
            ErrorKind::Protocol,
            format!("The arguments of the call to {tool} were not a JSON object."),
        )),
        Err(e) => Err(ProviderError::new(
            ErrorKind::Protocol,
            format!("The arguments of the call to {tool} were not valid JSON: {e}"),
        )),
    }
}

/// Decodes `data` (one event each) and finishes the stream.
#[cfg(test)]
pub(crate) fn decode_all(
    decoder: &mut dyn Decoder,
    data: &[&str],
) -> Result<Vec<StreamEvent>, ProviderError> {
    let mut out = Vec::new();
    for d in data {
        decoder.event(
            SseEvent {
                event: None,
                data: (*d).to_owned(),
            },
            &mut out,
        )?;
    }
    decoder.finish(&mut out)?;
    Ok(out)
}
