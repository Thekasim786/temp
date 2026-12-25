//! What the editor and `knurl-plugin` say to each other: [`Request`]s on standard
//! input, a [`Reply`] to each on standard output. Both are JSON after their length, so a
//! large document is read in one go and never searched for its end.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::Row;

/// Documents larger than this are not given to plugins, in bytes.
pub const MAX_TEXT: usize = 4 * 1024 * 1024;
/// The largest request: the text, which JSON can make longer, and what goes with it.
pub const MAX_REQUEST: u64 = 6 * MAX_TEXT as u64 + 1024 * 1024;
/// The largest reply.
pub const MAX_ANSWER: u64 = MAX_REQUEST;
/// Most edits in one answer.
const MAX_EDITS: usize = 100_000;

/// Writes one message.
pub fn write_message(to: &mut impl Write, message: &[u8]) -> io::Result<()> {
    let len = u32::try_from(message.len()).map_err(|_| io::Error::other("too large"))?;
    to.write_all(&len.to_le_bytes())?;
    to.write_all(message)?;
    to.flush()
}

/// Reads one message of at most `max` bytes; `None` at the end.
pub fn read_message(from: &mut impl Read, max: u64) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0; 4];
    match from.read_exact(&mut len) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        done => done?,
    }
    let len = u64::from(u32::from_le_bytes(len));
    if len > max {
        return Err(io::Error::other("a message is larger than allowed"));
    }
    // Grows with what really comes: the length is only a claim.
    let mut message = Vec::new();
    from.take(len).read_to_end(&mut message)?;
    match message.len() as u64 == len {
        true => Ok(Some(message)),
        false => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

/// Run something of a plugin.
#[derive(Debug, Deserialize, Serialize)]
pub struct Request {
    /// The folder it may read, if it may.
    pub root: Option<PathBuf>,
    pub call: Call,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Call {
    Command {
        command: String,
        input: Input,
    },
    /// For the agent. `arguments` is a JSON object as text.
    Tool {
        name: String,
        arguments: String,
    },
    /// The rows of a view, for the document it is of, if it is of one.
    View {
        view: String,
        input: Option<Input>,
    },
}

/// The document the command is for. Places are byte offsets in `text`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Input {
    /// Relative to the open folder with `/`, or only the name.
    pub file: Option<String>,
    /// VS Code's language id.
    pub language: String,
    pub text: String,
    pub selections: Vec<Selection>,
    pub tab_size: u32,
    pub insert_spaces: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Selection {
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Edit {
    pub start: u32,
    pub end: u32,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Output {
    pub edits: Vec<Edit>,
    /// For the status bar.
    pub message: Option<String>,
}

/// What a call gave.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Answer {
    Command(Output),
    /// What the agent reads.
    Tool(String),
    View(Vec<Row>),
}

/// Something in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Reply {
    /// The answer, or why there is none.
    pub result: Result<Answer, String>,
    /// What the plugin wrote down on the way.
    pub log: Vec<String>,
}

/// A plugin's edits as edits of the document with the text `text`, in its characters:
/// sorted, apart from each other and at real places. Anything else is refused as a whole,
/// since half of a change is worse than none.
pub fn checked_edits(text: &str, edits: Vec<Edit>) -> Result<Vec<text::ops::Edit>, String> {
    if edits.len() > MAX_EDITS {
        return Err("it made too many changes at once".into());
    }
    let mut edits = edits;
    // Stable: two insertions at one place stay in the plugin's order.
    edits.sort_by_key(|e| (e.start, e.end));
    let mut out = Vec::with_capacity(edits.len());
    // Offsets rise, so characters are counted in one pass.
    let (mut byte, mut chars) = (0, 0);
    let mut to_chars = |at: u32| {
        let at = at as usize;
        let piece = text.get(byte..at)?;
        chars += piece.chars().count();
        byte = at;
        Some(chars)
    };
    for edit in edits {
        let place = (edit.start <= edit.end)
            .then(|| Some(to_chars(edit.start)?..to_chars(edit.end)?))
            .flatten()
            .ok_or("it wants to change a place that is not in the text")?;
        // The editor's texts have "\n" line ends.
        let text = match edit.text.contains('\r') {
            true => edit.text.replace("\r\n", "\n").replace('\r', "\n"),
            false => edit.text,
        };
        out.push(text::ops::Edit::new(place, text));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(start: u32, end: u32, text: &str) -> Edit {
        Edit {
            start,
            end,
            text: text.into(),
        }
    }

    #[test]
    fn messages_are_read_as_written() {
        let mut bytes = Vec::new();
        for message in [&b"one"[..], b"", b"three"] {
            write_message(&mut bytes, message).unwrap();
        }
        let mut from = &bytes[..];
        let mut next = || read_message(&mut from, 5).unwrap();
        assert_eq!(next().unwrap(), b"one");
        assert_eq!(next().unwrap(), b"");
        assert_eq!(next().unwrap(), b"three");
        assert_eq!(next(), None);
        assert!(read_message(&mut &bytes[..], 2).is_err());
        assert!(read_message(&mut &bytes[..5], 5).is_err());
    }

    #[test]
    fn places_become_characters() {
        // é is two bytes.
        let edits = checked_edits("éa\nb", vec![edit(4, 5, "B"), edit(0, 2, "e\r\n")]).unwrap();
        assert_eq!(edits[0].range, 0..1);
        assert_eq!(edits[0].text.to_string(), "e\n");
        assert_eq!(edits[1].range, 3..4);
    }

    #[test]
    fn impossible_places_are_refused() {
        for bad in [
            vec![edit(1, 2, "")],                 // inside é
            vec![edit(0, 99, "")],                // past the end
            vec![edit(3, 2, "")],                 // backwards
            vec![edit(0, 3, ""), edit(2, 4, "")], // on top of each other
            vec![edit(u32::MAX, u32::MAX, "")],
        ] {
            assert!(checked_edits("éa\nb", bad.clone()).is_err(), "{bad:?}");
        }
        assert_eq!(checked_edits("", vec![edit(0, 0, "x")]).unwrap().len(), 1);
    }
}
