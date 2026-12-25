//! An example plugin for Knurl: commands for lines of text, a formatter, an item in the
//! status bar and a tool for the agent.
//!
//! It asks for no permissions, so all it ever sees is the document it is used on.

use std::collections::HashSet;

wit_bindgen::generate!({
    path: "../../../crates/plugin-host/wit",
    world: "plugin-with-tools",
});

use knurl::plugin::types::Edit;

struct TextTools;

impl Guest for TextTools {
    fn run(command: String, input: Input) -> Result<Output, String> {
        match command.as_str() {
            "sort" => Ok(change_lines(&input, |lines| {
                let before = lines.clone();
                lines.sort_unstable();
                match before == *lines {
                    true => "the lines are sorted already".into(),
                    false => format!("sorted {} lines", lines.len()),
                }
            })),
            "unique" => Ok(change_lines(&input, |lines| {
                let before = lines.len();
                let mut seen = HashSet::new();
                lines.retain(|line| seen.insert(*line));
                format!("removed {} lines", before - lines.len())
            })),
            "count" => {
                let text = selected(&input).map_or(input.text.as_str(), |(start, end)| {
                    &input.text[start..end]
                });
                Ok(Output {
                    edits: Vec::new(),
                    message: Some(format!("{} words", words(text))),
                })
            }
            "status" => Ok(Output {
                edits: Vec::new(),
                message: Some(match selected(&input) {
                    Some((start, end)) => {
                        format!("{} words selected", words(&input.text[start..end]))
                    }
                    None => format!("{} words", words(&input.text)),
                }),
            }),
            "format-ini" => Ok(format_ini(&input.text)),
            _ => Err(format!("there is no command {command}")),
        }
    }

    fn call_tool(name: String, arguments: String) -> Result<String, String> {
        // Written by a model: anything may be in it.
        let arguments: serde_json::Value =
            serde_json::from_str(&arguments).map_err(|e| e.to_string())?;
        let text = arguments["text"].as_str().ok_or("text is missing")?;
        match name.as_str() {
            "count" => Ok(format!(
                "{} lines, {} words, {} characters",
                text.lines().count(),
                words(text),
                text.chars().count()
            )),
            _ => Err(format!("there is no tool {name}")),
        }
    }
}

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// The main selection, if there is one.
fn selected(input: &Input) -> Option<(usize, usize)> {
    let main = input.selections.first()?;
    (main.start < main.end).then_some((main.start as usize, main.end as usize))
}

/// Replaces the selected lines, or all of them, by what `change` makes of them.
fn change_lines(input: &Input, change: impl FnOnce(&mut Vec<&str>) -> String) -> Output {
    let text = &input.text;
    let (start, end) = match selected(input) {
        // Whole lines; a selection that ends at the start of a line does not mean that line.
        Some((start, end)) => {
            let start = text[..start].rfind('\n').map_or(0, |i| i + 1);
            let end = if text[..end].ends_with('\n') { end - 1 } else { end };
            let end = end.max(start);
            (start, text[end..].find('\n').map_or(text.len(), |i| end + i))
        }
        None => (0, text.trim_end_matches('\n').len()),
    };
    let mut lines: Vec<&str> = text[start..end].split('\n').collect();
    let message = change(&mut lines);
    let new = lines.join("\n");
    let edits = match new == text[start..end] {
        true => Vec::new(),
        false => vec![Edit {
            start: start as u32,
            end: end as u32,
            text: new,
        }],
    };
    Output {
        edits,
        message: Some(message),
    }
}

/// `key = value`, with one space around the sign, and nothing at the ends of lines.
fn format_ini(text: &str) -> Output {
    let mut edits = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let trimmed = line.trim();
        let new = match trimmed.split_once('=') {
            Some((key, value)) if !trimmed.starts_with(['[', ';', '#']) => {
                format!("{} = {}", key.trim_end(), value.trim_start())
                    .trim_end()
                    .to_owned()
            }
            _ => trimmed.to_owned(),
        };
        if new != line {
            edits.push(Edit {
                start: at as u32,
                end: (at + line.len()) as u32,
                text: new,
            });
        }
        at += line.len() + 1;
    }
    Output {
        edits,
        message: None,
    }
}

export!(TextTools);
