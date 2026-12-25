//! Helpers for the agent's file requests that do not depend on the editor.

/// The lines `line..line + limit` of `text` (`line` 1-based), with their line endings,
/// as `fs/read_text_file` asks. Without `line` it starts at the first line; without
/// `limit` it runs to the end. A start past the end gives an empty string.
pub fn line_window(text: &str, line: Option<u32>, limit: Option<u32>) -> &str {
    if line.unwrap_or(1) <= 1 && limit.is_none() {
        return text;
    }
    let skip = line.unwrap_or(1).saturating_sub(1) as usize;
    let mut starts = text
        .match_indices('\n')
        .map(|(i, _)| i + 1)
        .filter(|&i| i < text.len());
    let start = if skip == 0 {
        0
    } else {
        match starts.nth(skip - 1) {
            Some(start) => start,
            None => return "",
        }
    };
    let end = match limit {
        Some(0) => start,
        Some(n) => text[start..]
            .match_indices('\n')
            .nth(n as usize - 1)
            .map_or(text.len(), |(i, _)| start + i + 1),
        None => text.len(),
    };
    &text[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_of_lines() {
        let text = "one\ntwo\r\nthree\nfour";
        assert_eq!(line_window(text, None, None), text);
        assert_eq!(line_window(text, Some(1), Some(1)), "one\n");
        assert_eq!(line_window(text, Some(2), Some(2)), "two\r\nthree\n");
        assert_eq!(line_window(text, Some(3), None), "three\nfour");
        assert_eq!(line_window(text, Some(4), Some(10)), "four");
        assert_eq!(line_window(text, Some(5), None), "");
        assert_eq!(line_window(text, Some(2), Some(0)), "");
        assert_eq!(line_window("a\n", Some(2), None), "");
        assert_eq!(line_window("", Some(1), Some(3)), "");
        assert_eq!(line_window(text, Some(0), Some(1)), "one\n");
    }
}
