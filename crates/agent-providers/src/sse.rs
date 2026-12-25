//! Server-sent events, the framing every provider streams in: `field: value` lines,
//! an empty line ending each event. Bytes may arrive split anywhere (inside a line,
//! between `\r` and `\n`, inside a UTF-8 character); the parser keeps what it needs
//! between chunks and nothing more, with limits so a server cannot make it grow
//! without end.

use crate::error::{ErrorKind, ProviderError};

/// Longest line accepted.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Largest event (its data lines together) accepted.
const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` name, if the server gave one.
    pub event: Option<String>,
    pub data: String,
}

#[derive(Default)]
pub struct SseParser {
    /// The current line, until its end arrives.
    line: Vec<u8>,
    /// The last byte was `\r`: a `\n` right after it is the same line end.
    after_cr: bool,
    event: Option<String>,
    data: String,
    has_data: bool,
}

impl SseParser {
    /// Reads `bytes`, adding each event they complete to `out`.
    pub fn feed(&mut self, mut bytes: &[u8], out: &mut Vec<SseEvent>) -> Result<(), ProviderError> {
        if self.after_cr && bytes.first() == Some(&b'\n') {
            bytes = &bytes[1..];
        }
        self.after_cr = false;
        while let Some(end) = bytes.iter().position(|&b| b == b'\n' || b == b'\r') {
            self.push_line_bytes(&bytes[..end])?;
            let line = std::mem::take(&mut self.line);
            self.line_done(&line, out)?;
            // Keep the buffer's capacity for the next line.
            self.line = line;
            self.line.clear();
            let cr = bytes[end] == b'\r';
            bytes = &bytes[end + 1..];
            if cr {
                match bytes.first() {
                    Some(b'\n') => bytes = &bytes[1..],
                    Some(_) => {}
                    None => self.after_cr = true,
                }
            }
        }
        self.push_line_bytes(bytes)
    }

    fn push_line_bytes(&mut self, bytes: &[u8]) -> Result<(), ProviderError> {
        if self.line.len() + bytes.len() > MAX_LINE_BYTES {
            return Err(ProviderError::new(
                ErrorKind::Protocol,
                "The provider sent a line longer than 4 MB.",
            ));
        }
        self.line.extend_from_slice(bytes);
        Ok(())
    }

    fn line_done(&mut self, line: &[u8], out: &mut Vec<SseEvent>) -> Result<(), ProviderError> {
        if line.is_empty() {
            if self.has_data {
                out.push(SseEvent {
                    event: self.event.take(),
                    data: std::mem::take(&mut self.data),
                });
                self.has_data = false;
            } else {
                self.event = None;
            }
            return Ok(());
        }
        if line[0] == b':' {
            return Ok(()); // a comment (keep-alive)
        }
        let (field, value) = match line.iter().position(|&b| b == b':') {
            Some(colon) => {
                let value = &line[colon + 1..];
                (&line[..colon], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (line, &[][..]),
        };
        match field {
            b"data" => {
                if self.data.len() + value.len() + 1 > MAX_EVENT_BYTES {
                    return Err(ProviderError::new(
                        ErrorKind::Protocol,
                        "The provider sent an event larger than 16 MB.",
                    ));
                }
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(&String::from_utf8_lossy(value));
                self.has_data = true;
            }
            b"event" => self.event = Some(String::from_utf8_lossy(value).into_owned()),
            _ => {} // id, retry and unknown fields are not used
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_in_chunks(input: &[u8], chunk: usize) -> Vec<SseEvent> {
        let mut parser = SseParser::default();
        let mut out = Vec::new();
        for piece in input.chunks(chunk) {
            parser.feed(piece, &mut out).unwrap();
        }
        out
    }

    #[test]
    fn events_are_the_same_however_the_bytes_are_split() {
        let input = "event: message_start\ndata: {\"a\":1}\n\n: keep-alive\n\r\nevent: delta\r\ndata: one\r\ndata:two\r\n\r\ndata: é😀\n\nid: 3\nretry: 10\ndata\n\n";
        let expected = vec![
            SseEvent {
                event: Some("message_start".into()),
                data: "{\"a\":1}".into(),
            },
            SseEvent {
                event: Some("delta".into()),
                data: "one\ntwo".into(),
            },
            SseEvent {
                event: None,
                data: "é😀".into(),
            },
            SseEvent {
                event: None,
                data: String::new(),
            },
        ];
        for chunk in 1..=input.len() {
            assert_eq!(
                parse_in_chunks(input.as_bytes(), chunk),
                expected,
                "chunks of {chunk}"
            );
        }
    }

    #[test]
    fn a_lone_cr_ends_a_line() {
        let events = parse_in_chunks(b"data: a\r\rdata: b\r\r", 64);
        let data: Vec<&str> = events.iter().map(|e| e.data.as_str()).collect();
        assert_eq!(data, ["a", "b"]);
    }

    #[test]
    fn an_unfinished_event_is_not_delivered() {
        assert!(parse_in_chunks(b"data: partial\n", 64).is_empty());
    }

    #[test]
    fn an_endless_line_is_refused() {
        let mut parser = SseParser::default();
        let mut out = Vec::new();
        let chunk = vec![b'x'; 1024 * 1024];
        let result = (0..5).try_for_each(|_| parser.feed(&chunk, &mut out));
        assert_eq!(result.unwrap_err().kind, ErrorKind::Protocol);
    }
}
