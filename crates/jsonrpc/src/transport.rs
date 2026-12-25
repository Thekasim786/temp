//! Message framing, two kinds:
//!
//! - [`Framing::ContentLength`] (LSP, DAP): a `Content-Length` header block, a blank
//!   line, then a JSON body of exactly that many bytes.
//! - [`Framing::Lines`] (ACP): one JSON message per line. JSON text never holds a raw
//!   newline, so a line is a message.
//!
//! The other side is a separate program and its output is untrusted: header lines,
//! lines and bodies have size limits, so a broken or hostile server cannot make us
//! allocate without bound or wait forever for a header that never ends.

use std::io::{self, BufRead, Write};

/// Largest message body accepted. Big enough for a workspace-wide symbol list or the
/// diagnostics of a huge file; anything larger is treated as a broken server.
pub const MAX_MESSAGE_BYTES: usize = 128 * 1024 * 1024;

/// How messages are delimited on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    ContentLength,
    Lines,
}

impl Framing {
    /// Reads one message body. `Ok(None)` at a clean end of the stream.
    pub fn read(self, reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
        match self {
            Framing::ContentLength => read_message(reader),
            Framing::Lines => read_line_message(reader),
        }
    }

    /// Writes one message body and flushes it.
    pub fn write(self, writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
        match self {
            Framing::ContentLength => write_message(writer, body),
            Framing::Lines => write_line_message(writer, body),
        }
    }
}

/// Longest header line accepted.
const MAX_HEADER_LINE: usize = 8 * 1024;

/// Most header lines in one message (servers send one or two).
const MAX_HEADERS: usize = 32;

/// Reads one message body. `Ok(None)` at a clean end of the stream (between
/// messages); an error for anything malformed or cut off.
pub fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length = None;
    let mut line = Vec::new();
    let mut headers = 0;
    loop {
        line.clear();
        let read = io::Read::take(&mut *reader, MAX_HEADER_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return if headers == 0 {
                Ok(None)
            } else {
                Err(invalid("stream ended inside a header"))
            };
        }
        if line.len() > MAX_HEADER_LINE || line.last() != Some(&b'\n') {
            return Err(invalid("header line too long or cut off"));
        }
        let text = std::str::from_utf8(&line)
            .map_err(|_| invalid("header is not UTF-8"))?
            .trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            if headers == 0 {
                // Stray blank lines between messages are tolerated.
                continue;
            }
            break;
        }
        headers += 1;
        if headers > MAX_HEADERS {
            return Err(invalid("too many header lines"));
        }
        let Some((name, value)) = text.split_once(':') else {
            return Err(invalid("header line without a colon"));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            let value: usize = value
                .trim()
                .parse()
                .map_err(|_| invalid("Content-Length is not a number"))?;
            if value > MAX_MESSAGE_BYTES {
                return Err(invalid("message is too large"));
            }
            length = Some(value);
        }
        // Content-Type and unknown headers are ignored: the body is always UTF-8 JSON.
    }
    let length = length.ok_or_else(|| invalid("message without Content-Length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

/// Writes one message and flushes it.
pub fn write_message(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(body)?;
    writer.flush()
}

/// Reads one newline-terminated message, skipping blank lines. `Ok(None)` at a clean
/// end of the stream; a last message without its newline is still accepted.
pub fn read_line_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = io::Read::take(&mut *reader, MAX_MESSAGE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(None);
        }
        if line.len() > MAX_MESSAGE_BYTES {
            return Err(invalid("message is too large"));
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if !line.iter().all(u8::is_ascii_whitespace) {
            return Ok(Some(line));
        }
    }
}

/// Writes one message as a line and flushes it. A body holding a raw newline would be
/// read back as two messages, so it is refused (serialized JSON never holds one).
pub fn write_line_message(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    if body.contains(&b'\n') {
        return Err(invalid("a line-framed message cannot contain a newline"));
    }
    writer.write_all(body)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn read_all(input: &[u8]) -> Vec<io::Result<Option<Vec<u8>>>> {
        let mut reader = Cursor::new(input.to_vec());
        let mut out = Vec::new();
        loop {
            let next = read_message(&mut reader);
            let stop = !matches!(next, Ok(Some(_)));
            out.push(next);
            if stop {
                return out;
            }
        }
    }

    #[test]
    fn messages_round_trip() {
        let mut buf = Vec::new();
        write_message(&mut buf, br#"{"a":1}"#).unwrap();
        write_message(&mut buf, "{\"é\":\"ü\"}".as_bytes()).unwrap();
        let got = read_all(&buf);
        assert_eq!(
            got[0].as_ref().unwrap().as_deref(),
            Some(&br#"{"a":1}"#[..])
        );
        assert_eq!(
            got[1].as_ref().unwrap().as_deref(),
            Some("{\"é\":\"ü\"}".as_bytes())
        );
        assert!(matches!(got[2], Ok(None)));
    }

    #[test]
    fn headers_are_case_insensitive_and_extra_ones_ignored() {
        let input = b"content-length: 2\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}";
        let got = read_all(input);
        assert_eq!(got[0].as_ref().unwrap().as_deref(), Some(&b"{}"[..]));
    }

    #[test]
    fn bare_newlines_are_accepted() {
        let got = read_all(b"Content-Length: 2\n\n{}");
        assert_eq!(got[0].as_ref().unwrap().as_deref(), Some(&b"{}"[..]));
    }

    #[test]
    fn line_messages_round_trip() {
        let mut buf = Vec::new();
        write_line_message(&mut buf, br#"{"a":1}"#).unwrap();
        write_line_message(&mut buf, "{\"é\":\"a\\nb\"}".as_bytes()).unwrap();
        assert!(write_line_message(&mut buf, b"{\n}").is_err());
        buf.extend_from_slice(b"\r\n   \n{\"crlf\":true}\r\n{\"last\":1}");
        let mut reader = Cursor::new(buf);
        let mut next = || Framing::Lines.read(&mut reader).unwrap();
        assert_eq!(next().as_deref(), Some(&br#"{"a":1}"#[..]));
        assert_eq!(next().as_deref(), Some("{\"é\":\"a\\nb\"}".as_bytes()));
        assert_eq!(next().as_deref(), Some(&br#"{"crlf":true}"#[..]));
        assert_eq!(next().as_deref(), Some(&br#"{"last":1}"#[..]));
        assert_eq!(next(), None);
    }

    #[test]
    fn malformed_input_is_an_error_not_a_hang_or_a_huge_allocation() {
        let too_big = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1);
        let long_line = format!("X-{}: 1\r\n\r\n", "a".repeat(MAX_HEADER_LINE));
        let many = "X: 1\r\n".repeat(MAX_HEADERS + 1) + "\r\n";
        for input in [
            too_big.as_bytes(),
            long_line.as_bytes(),
            many.as_bytes(),
            b"Content-Length: abc\r\n\r\n",
            b"Content-Length 2\r\n\r\n{}",
            b"Content-Type: x\r\n\r\n{}",
            b"Content-Length: 10\r\n\r\n{}",
            b"Content-Length: 2\r\n",
        ] {
            let got = read_all(input);
            assert!(
                got.last().unwrap().is_err(),
                "{:?}",
                String::from_utf8_lossy(input)
            );
        }
    }
}
