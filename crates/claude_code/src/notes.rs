//! How attached files and selections are written into a message, and read back from
//! a saved conversation. One place for both, so they cannot drift apart.

const FILE: &str = "The user attached the file ";
const FILE_END: &str = " (relative to the working folder); read it if you need its contents.";
const SELECTION: &str = "The user selected this text in ";

/// The line naming an attached file; `name` is relative to the working folder.
pub fn file(name: &str) -> String {
    format!("{FILE}{name}{FILE_END}")
}

/// A selection as text: where it is from (`label`, such as `a.py:3-5`), then the text
/// in a code fence longer than any run of backticks in it, so it cannot end early.
pub fn selection(label: &str, language: &str, text: &str) -> String {
    let fence = fence(text);
    format!("{SELECTION}{label}:\n{fence}{language}\n{text}\n{fence}")
}

/// What a note written by [`file`] or [`selection`] attached: its label, and whether
/// it is a selection. `None` for any other text.
pub fn read(text: &str) -> Option<(&str, bool)> {
    if let Some(name) = text
        .strip_prefix(FILE)
        .and_then(|t| t.strip_suffix(FILE_END))
    {
        return Some((name, false));
    }
    let rest = text.strip_prefix(SELECTION)?;
    let (label, body) = rest.split_once(":\n")?;
    body.starts_with("```").then_some((label, true))
}

fn fence(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_read_back() {
        assert_eq!(read(&file("src/a.rs")), Some(("src/a.rs", false)));
        assert_eq!(
            read(&selection("a.py:3-5", "python", "x = 1")),
            Some(("a.py:3-5", true))
        );
        assert_eq!(read("hello"), None);
        assert_eq!(read("The user attached the file x"), None);
    }

    #[test]
    fn backticks_in_a_selection_cannot_close_its_fence() {
        assert_eq!(fence("no ticks"), "```");
        assert_eq!(fence("a ``` b"), "````");
        assert_eq!(fence("`````"), "``````");
        assert_eq!(
            selection("a.md:1", "", "```"),
            "The user selected this text in a.md:1:\n````\n```\n````"
        );
    }
}
