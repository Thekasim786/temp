//! What a plugin's view shows: rows that only describe, drawn by the editor.

use serde::{Deserialize, Serialize};

/// Rows of one view.
pub const MAX_ROWS: usize = 5000;
/// Deeper rows are put at this depth.
const MAX_DEPTH: u32 = 20;
/// Longest label or detail, in characters.
const MAX_WORDS: usize = 200;
/// Longest path or id, in bytes.
const MAX_PATH: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Row {
    pub depth: u32,
    pub label: String,
    pub detail: Option<String>,
    /// The name of a file whose icon it gets.
    pub icon: Option<String>,
    pub click: Option<Click>,
    pub open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Click {
    /// A line (the first is 1) of a file in the open folder, or without one of the
    /// document the view was made of.
    Open {
        file: Option<String>,
        line: u32,
    },
    Run(String),
}

/// Rows as they may be shown: not too many, none too long, and each at most one deeper
/// than the one before it. Also how many were left out.
pub fn checked_rows(mut rows: Vec<Row>) -> (Vec<Row>, usize) {
    let left_out = rows.len().saturating_sub(MAX_ROWS);
    rows.truncate(MAX_ROWS);
    let mut deepest = 0;
    for row in &mut rows {
        row.depth = row.depth.min(deepest).min(MAX_DEPTH);
        deepest = row.depth + 1;
        shorten(&mut row.label);
        row.detail.iter_mut().for_each(shorten);
        row.icon.iter_mut().for_each(shorten);
        let long = |text: &String| text.len() > MAX_PATH;
        let too_long = match &row.click {
            Some(Click::Open { file, .. }) => file.as_ref().is_some_and(long),
            Some(Click::Run(command)) => long(command),
            None => false,
        };
        if too_long {
            row.click = None;
        }
    }
    (rows, left_out)
}

fn shorten(words: &mut String) {
    if let Some((at, _)) = words.char_indices().nth(MAX_WORDS) {
        words.truncate(at);
        words.push('\u{2026}');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_made_fit_to_show() {
        let row = |depth: u32| Row {
            depth,
            label: "é".repeat(300),
            click: Some(Click::Run("x".repeat(5000))),
            ..Row::default()
        };
        let (rows, left_out) = checked_rows(vec![row(7), row(9), row(1), row(0), row(u32::MAX)]);
        let depths: Vec<_> = rows.iter().map(|r| r.depth).collect();
        assert_eq!((depths, left_out), (vec![0, 1, 1, 0, 1], 0));
        assert_eq!(rows[0].label.chars().count(), MAX_WORDS + 1);
        assert_eq!(rows[0].click, None);

        let (rows, left_out) = checked_rows((0..6000).map(row).collect());
        assert_eq!((rows.len(), left_out), (MAX_ROWS, 1000));
        assert!(rows.iter().all(|r| r.depth <= MAX_DEPTH));
    }
}
