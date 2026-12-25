//! JSON with comments and trailing commas: the format of VS Code's `settings.json` and
//! `keybindings.json`, which people copy over.
//!
//! Files are read by blanking comments and trailing commas *in place* (every other byte
//! keeps its offset, so parse errors point at the right line), and written by editing
//! the original text surgically, so the user's comments, ordering and layout survive
//! every change the editor makes.

use std::ops::Range;

use anyhow::{Context as _, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Returns `text` with comments, trailing commas and a leading BOM replaced by spaces.
/// Newlines inside block comments are kept, so line numbers do not move.
pub fn strip(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    if bytes.starts_with("\u{feff}".as_bytes()) {
        out[..3].fill(b' ');
        i = 3;
    }
    let mut in_string = false;
    // The last byte that is neither whitespace nor inside a comment.
    let mut last_significant: Option<usize> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            match b {
                b'\\' => i += 2,
                b'"' => {
                    in_string = false;
                    last_significant = Some(i);
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        match b {
            b'"' => {
                in_string = true;
                last_significant = Some(i);
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = text[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |p| i + 2 + p + 2);
                for byte in &mut out[i..end] {
                    if *byte != b'\n' && *byte != b'\r' {
                        *byte = b' ';
                    }
                }
                i = end;
            }
            b'}' | b']' => {
                if let Some(j) = last_significant
                    && out[j] == b','
                {
                    out[j] = b' ';
                }
                last_significant = Some(i);
                i += 1;
            }
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            _ => {
                last_significant = Some(i);
                i += 1;
            }
        }
    }
    // Only whole multi-byte characters inside comments were replaced, byte by byte, with
    // ASCII spaces, so the result is still valid UTF-8.
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Parses JSONC. Error positions refer to the original text.
pub fn parse<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    serde_json::from_str(&strip(text))
}

/// Whether the text has no content besides whitespace and comments.
pub fn is_blank(text: &str) -> bool {
    strip(text).trim().is_empty()
}

/// One member of the top-level object, or one element of the top-level array.
#[derive(Debug, Clone)]
struct Entry {
    /// Object members: the decoded key.
    key: Option<String>,
    /// From the key (or the element) to the end of the value.
    span: Range<usize>,
}

/// The top-level container: where its brackets are and what it holds.
#[derive(Debug)]
struct Container {
    close: usize,
    entries: Vec<Entry>,
}

fn skip_ws(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// End (exclusive) of the JSON value starting at `i`, in stripped text.
fn value_end(s: &[u8], i: usize) -> Result<usize> {
    match s.get(i) {
        Some(b'"') => string_end(s, i),
        Some(b'{' | b'[') => {
            let mut depth = 0usize;
            let mut j = i;
            while j < s.len() {
                match s[j] {
                    b'"' => {
                        j = string_end(s, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            bail!("unclosed bracket")
        }
        Some(_) => {
            let mut j = i;
            while j < s.len() && !matches!(s[j], b',' | b'}' | b']') && !s[j].is_ascii_whitespace()
            {
                j += 1;
            }
            Ok(j)
        }
        None => bail!("unexpected end of file"),
    }
}

fn string_end(s: &[u8], i: usize) -> Result<usize> {
    let mut j = i + 1;
    while j < s.len() {
        match s[j] {
            b'\\' => j += 2,
            b'"' => return Ok(j + 1),
            _ => j += 1,
        }
    }
    bail!("unclosed string")
}

/// Locates the top-level container and its entries. `stripped` must come from [`strip`]
/// and already be known to parse.
fn container(stripped: &str) -> Result<Container> {
    let s = stripped.as_bytes();
    let open = skip_ws(s, 0);
    let is_object = match s.get(open) {
        Some(b'{') => true,
        Some(b'[') => false,
        _ => bail!("expected an object or an array"),
    };
    let mut entries = Vec::new();
    let mut i = skip_ws(s, open + 1);
    loop {
        match s.get(i) {
            Some(b'}' | b']') => break,
            None => bail!("unexpected end of file"),
            _ => {}
        }
        let start = i;
        let key = if is_object {
            let key_end = string_end(s, i)?;
            let key: String = serde_json::from_str(&stripped[i..key_end]).context("invalid key")?;
            i = skip_ws(s, key_end);
            if s.get(i) != Some(&b':') {
                bail!("expected ':'");
            }
            i = skip_ws(s, i + 1);
            Some(key)
        } else {
            None
        };
        let end = value_end(s, i)?;
        entries.push(Entry {
            key,
            span: start..end,
        });
        i = skip_ws(s, end);
        if s.get(i) == Some(&b',') {
            i = skip_ws(s, i + 1);
        }
    }
    Ok(Container { close: i, entries })
}

/// Indentation of the line that `pos` is on.
fn indent_at(text: &str, pos: usize) -> &str {
    let line_start = text[..pos].rfind('\n').map_or(0, |p| p + 1);
    let rest = &text[line_start..];
    let n = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    &rest[..n]
}

/// `value` pretty-printed, with continuation lines indented by `indent`.
fn render(value: &Value, indent: &str) -> String {
    let pretty = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into());
    pretty.replace('\n', &format!("\n{indent}"))
}

/// Position of the comma right after `end` in the original text, if the next character
/// that is neither whitespace nor in a comment is one (`1 /* why */,` has its comma). A
/// comma inside a comment is never mistaken for a separator; a trailing comma (blanked by
/// [`strip`]) is found.
fn comma_after(text: &str, end: usize) -> Option<usize> {
    let s = text.as_bytes();
    let mut i = skip_ws(s, end);
    loop {
        if s[i..].starts_with(b"//") {
            let line_end = s[i..].iter().position(|&b| b == b'\n')?;
            i = skip_ws(s, i + line_end);
        } else if s[i..].starts_with(b"/*") {
            let close = s[i + 2..].windows(2).position(|w| w == b"*/")?;
            i = skip_ws(s, i + 2 + close + 2);
        } else {
            break;
        }
    }
    (s.get(i) == Some(&b',')).then_some(i)
}

/// Inserts `item` (already rendered, e.g. `"key": value`) as the last entry, indented
/// like the existing entries.
fn append(text: &str, c: &Container, item: &str) -> String {
    let unit = c
        .entries
        .first()
        .map(|e| indent_at(text, e.span.start).to_string())
        .filter(|i| !i.is_empty())
        .unwrap_or_else(|| "    ".to_string());
    let item = item.replace('\n', &format!("\n{unit}"));
    match c.entries.last() {
        Some(last) => {
            // Insert after the existing trailing comma, or add the separating one.
            let (at, comma) = match comma_after(text, last.span.end) {
                Some(p) => (p + 1, ""),
                None => (last.span.end, ","),
            };
            format!("{}{comma}\n{unit}{item}{}", &text[..at], &text[at..])
        }
        None => {
            let before = text[..c.close].trim_end_matches([' ', '\t']);
            let newline = if before.ends_with('\n') { "" } else { "\n" };
            format!("{before}{newline}{unit}{item}\n{}", &text[c.close..])
        }
    }
}

/// Removes entry `index` and one separating comma, keeping comments on neighbouring
/// lines, and drops the line it leaves empty.
fn remove(text: &str, c: &Container, index: usize) -> String {
    let entry = &c.entries[index];
    let mut start = entry.span.start;
    let mut end = entry.span.end;
    // The comma separating it from a neighbour: the one after it, or for the last entry
    // the one before it. Both are removed, never one of each.
    let mut separator_before = None;
    match comma_after(text, end) {
        Some(p) => end = p + 1,
        None if index > 0 => separator_before = comma_after(text, c.entries[index - 1].span.end),
        None => {}
    }
    // Take the whole line if the entry was alone on it.
    let line_start = text[..start].rfind('\n').map_or(0, |p| p + 1);
    let rest = &text[end..];
    let after_spaces = rest.trim_start_matches([' ', '\t']);
    if text[line_start..start].trim().is_empty()
        && let Some(after_newline) = after_spaces
            .strip_prefix("\r\n")
            .or_else(|| after_spaces.strip_prefix('\n'))
    {
        start = line_start;
        end = text.len() - after_newline.len();
    }
    let mut out = String::with_capacity(text.len());
    match separator_before {
        Some(comma) => {
            out.push_str(&text[..comma]);
            out.push_str(&text[comma + 1..start]);
        }
        None => out.push_str(&text[..start]),
    }
    out.push_str(&text[end..]);
    out
}

/// Sets (or, with `None`, removes) top-level key `key` in an object document.
/// A blank document becomes a new object.
pub fn set_member(text: &str, key: &str, value: Option<&Value>) -> Result<String> {
    if is_blank(text) {
        return Ok(match value {
            Some(v) => format!(
                "{text}{{\n    {}: {}\n}}\n",
                Value::from(key),
                render(v, "    ")
            ),
            None => text.to_string(),
        });
    }
    let stripped = strip(text);
    serde_json::from_str::<serde_json::Map<String, Value>>(&stripped)
        .context("the file is not a valid JSON object")?;
    let c = container(&stripped)?;
    // The last occurrence wins when a key repeats, as in the parser.
    let found = c
        .entries
        .iter()
        .rposition(|e| e.key.as_deref() == Some(key));
    Ok(match (found, value) {
        (Some(ix), Some(v)) => {
            let span = &c.entries[ix].span;
            let s = stripped.as_bytes();
            // The colon follows the key string (which may itself contain ':').
            let colon = skip_ws(s, string_end(s, span.start)?);
            let value_start = skip_ws(s, colon + 1);
            let indent = indent_at(text, span.start).to_string();
            format!(
                "{}{}{}",
                &text[..value_start],
                render(v, &indent),
                &text[span.end..]
            )
        }
        (Some(ix), None) => remove(text, &c, ix),
        (None, Some(v)) => {
            let item = format!("{}: {}", Value::from(key), render(v, ""));
            append(text, &c, &item)
        }
        (None, None) => text.to_string(),
    })
}

/// Appends `item` to an array document. A blank document becomes `header` plus a new array.
pub fn push_item(text: &str, item: &Value, header: &str) -> Result<String> {
    if is_blank(text) {
        return Ok(format!("{header}[\n    {}\n]\n", render(item, "    ")));
    }
    let stripped = strip(text);
    serde_json::from_str::<Vec<Value>>(&stripped).context("the file is not a valid JSON array")?;
    let c = container(&stripped)?;
    Ok(append(text, &c, &render(item, "")))
}

/// Removes the array elements for which `remove_if` returns true.
pub fn remove_items(text: &str, mut remove_if: impl FnMut(&Value) -> bool) -> Result<String> {
    if is_blank(text) {
        return Ok(text.to_string());
    }
    let stripped = strip(text);
    let items: Vec<Value> =
        serde_json::from_str(&stripped).context("the file is not a valid JSON array")?;
    let doomed: Vec<usize> = (0..items.len()).filter(|&i| remove_if(&items[i])).collect();
    // One scan, then removal back to front: removing an entry never moves the ones
    // before it, and separators are re-read from the current text each time.
    let c = container(&stripped)?;
    let mut text = text.to_string();
    for &ix in doomed.iter().rev() {
        text = remove(&text, &c, ix);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn comments_and_trailing_commas_are_ignored() {
        let text = "\u{feff}// top\n{\n  \"a\": 1, /* x\n y */\n  \"b\": \"//not a comment\",\n}\n";
        let v: Value = parse(text).unwrap();
        assert_eq!(v, json!({"a": 1, "b": "//not a comment"}));
        assert_eq!(strip(text).len(), text.len());
        assert_eq!(strip(text).lines().count(), text.lines().count());
    }

    #[test]
    fn errors_point_at_the_original_line() {
        let err = parse::<Value>("// c\n// c\n{ \"a\": }").unwrap_err();
        assert_eq!(err.line(), 3);
    }

    #[test]
    fn set_member_keeps_comments() {
        let text = "{\n    // theme\n    \"a\": 1,\n    \"b\": [1, 2]\n}\n";
        let out = set_member(text, "a", Some(&json!("x"))).unwrap();
        assert_eq!(
            out,
            "{\n    // theme\n    \"a\": \"x\",\n    \"b\": [1, 2]\n}\n"
        );

        let out = set_member(text, "c", Some(&json!(true))).unwrap();
        assert_eq!(
            out,
            "{\n    // theme\n    \"a\": 1,\n    \"b\": [1, 2],\n    \"c\": true\n}\n"
        );

        let out = set_member(text, "b", None).unwrap();
        assert_eq!(out, "{\n    // theme\n    \"a\": 1\n}\n");

        let out = set_member(text, "a", None).unwrap();
        assert_eq!(out, "{\n    // theme\n    \"b\": [1, 2]\n}\n");
        assert!(parse::<Value>(&out).is_ok());

        let out = set_member("{ \"a:b\": 1 }", "a:b", Some(&json!(2))).unwrap();
        assert_eq!(out, "{ \"a:b\": 2 }");

        // A comment after the previous entry stays with it.
        let out = set_member("{\n  \"a\": 1, // keep\n  \"b\": 2\n}", "b", None).unwrap();
        assert_eq!(out, "{\n  \"a\": 1 // keep\n}");
    }

    #[test]
    fn set_member_handles_trailing_comma_empty_and_blank() {
        let out = set_member("{\n  \"a\": 1,\n}", "b", Some(&json!(2))).unwrap();
        assert_eq!(parse::<Value>(&out).unwrap(), json!({"a": 1, "b": 2}));

        let out = set_member("{}", "b", Some(&json!(2))).unwrap();
        assert_eq!(parse::<Value>(&out).unwrap(), json!({"b": 2}));

        let out = set_member("{\n  // only a comment\n}", "b", Some(&json!(2))).unwrap();
        assert!(out.contains("// only a comment"));
        assert_eq!(parse::<Value>(&out).unwrap(), json!({"b": 2}));

        let out = set_member("", "b", Some(&json!({"x": 1}))).unwrap();
        assert_eq!(parse::<Value>(&out).unwrap(), json!({"b": {"x": 1}}));
    }

    /// A comment between a value and its comma (review finding): adding after it must not
    /// add a second comma, and removing must take the comma too.
    #[test]
    fn a_comment_before_the_comma_keeps_the_file_valid() {
        for text in [
            "{\n  \"a\": 1 /* why */,\n}",
            "{\n  \"a\": 1 // why\n  ,\n}",
            "{ \"a\": 1 /* x */ /* y */ , }",
        ] {
            let out = set_member(text, "b", Some(&json!(2))).unwrap();
            assert_eq!(
                parse::<Value>(&out).unwrap(),
                json!({"a": 1, "b": 2}),
                "{out}"
            );
        }
        let text = "{\n  \"a\": 1 /* why */,\n  \"b\": 2\n}";
        let out = set_member(text, "a", None).unwrap();
        assert_eq!(parse::<Value>(&out).unwrap(), json!({"b": 2}), "{out}");
        let out = set_member(text, "b", None).unwrap();
        assert_eq!(parse::<Value>(&out).unwrap(), json!({"a": 1}), "{out}");
        // An unclosed comment is no comma, and nothing panics.
        assert!(set_member("{ \"a\": 1 /* open }", "b", Some(&json!(2))).is_err());
    }

    #[test]
    fn invalid_documents_are_not_edited() {
        assert!(set_member("{ \"a\": ", "a", Some(&json!(1))).is_err());
        assert!(push_item("{}", &json!(1), "").is_err());
    }

    #[test]
    fn array_items_are_added_and_removed_in_place() {
        let text = "// mine\n[\n    // first\n    { \"key\": \"a\" },\n    { \"key\": \"b\" }\n]\n";
        let out = push_item(text, &json!({"key": "c"}), "").unwrap();
        let v: Vec<Value> = parse(&out).unwrap();
        assert_eq!(v.len(), 3);
        assert!(out.starts_with("// mine\n[\n    // first\n"));

        let out = remove_items(&out, |v| v["key"] != "b").unwrap();
        assert_eq!(parse::<Value>(&out).unwrap(), json!([{"key": "b"}]));
        assert!(out.contains("// mine"));

        let out = push_item("", &json!({"key": "x"}), "// header\n").unwrap();
        assert!(out.starts_with("// header\n["));
        assert_eq!(parse::<Value>(&out).unwrap(), json!([{"key": "x"}]));
    }
}
