//! What the editor and `knurl-agent edit` say to each other. Not part of ACP: an
//! inline edit is one question with one answer, so it needs no session. The request is
//! one JSON document on the agent's standard input; the answer is one [`Update`] per
//! line on its standard output. A failure is a message on standard error and an exit
//! code other than 0.

use serde::{Deserialize, Serialize};

/// Largest request accepted, in bytes of JSON.
pub const MAX_REQUEST: usize = 2 * 1024 * 1024;

/// Whole lines of a file, and what to do with them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The file's name, for the model to know what it looks at. Never opened.
    pub file: String,
    /// The language's name.
    pub language: String,
    pub instruction: String,
    /// The lines to replace, without the last line ending.
    pub selection: String,
    /// Some of the text before and after them.
    pub before: String,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    /// The answer has this many lines so far.
    Progress { lines: usize },
    /// A failure that may pass: it is asked again.
    Retrying { reason: String },
    /// The last one: what replaces the lines, or why the model changed nothing.
    Done {
        result: Outcome,
        /// Billionths of a dollar, if it is known.
        cost: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Replace(String),
    /// The model's own words, untrusted.
    Unchanged(String),
}
