//! What a conversation puts into the model's context window, for the user to see: how
//! much each kind of content takes, and the largest single items.
//!
//! The total is what the provider counted last, where it did. The parts are estimates
//! from their length, so they are shown as shares of the whole.

use std::collections::HashMap;

use crate::compaction::{estimate, size, to_tokens};
use crate::session::{Event, last_compaction, visible_start};
use crate::tools::Registry;

/// Largest items listed.
const LARGEST: usize = 8;
/// Longest description of an item, in characters.
const MAX_LABEL: usize = 100;

/// The report as Markdown. `instructions` and `tools_len` are the bytes every request
/// starts with; `window` is the model's context window, if it is known.
pub(crate) fn report(
    events: &[Event],
    instructions: usize,
    tools: &Registry,
    tools_len: usize,
    window: Option<u32>,
) -> String {
    let visible = &events[visible_start(events)..];
    let summary = last_compaction(events).map_or(0, |(summary, _)| summary.len());
    let (mut yours, mut answers, mut results) = (0usize, 0usize, 0usize);
    // What each tool result answers, in words.
    let mut calls: HashMap<&str, String> = HashMap::new();
    let mut items: Vec<(usize, String)> = Vec::new();
    for event in visible {
        let bytes = size(event);
        match event {
            Event::UserMessage { text } => {
                yours = yours.saturating_add(bytes);
                items.push((bytes, format!("Your message: {text}")));
            }
            Event::AssistantMessage { tool_calls, .. } => {
                answers = answers.saturating_add(bytes);
                items.push((bytes, "An answer and its tool calls".into()));
                for call in tool_calls {
                    let what = match tools.get(&call.name) {
                        Some(tool) if call.input.is_object() => tool.describe(&call.input),
                        _ => call.name.clone(),
                    };
                    calls.insert(&call.id, what);
                }
            }
            Event::ToolResult { id, .. } => {
                results = results.saturating_add(bytes);
                let what = calls.get(id.as_str()).map_or("A tool result", |w| w);
                items.push((bytes, what.to_owned()));
            }
            _ => {}
        }
    }
    let total = estimate(events, instructions.saturating_add(tools_len));
    let rows = [
        ("Instructions", instructions),
        ("Descriptions of the tools", tools_len),
        ("Summary of the earlier conversation", summary),
        ("Your messages and attachments", yours),
        ("The agent's answers and tool calls", answers),
        ("Files read and other tool results", results),
    ];

    let mut out = match window {
        Some(window) => format!(
            "The conversation takes about **{total} of {window} tokens** ({}%) of the model's context window.\n",
            total.saturating_mul(100) / u64::from(window.max(1))
        ),
        None => format!(
            "The conversation takes about **{total} tokens**. The model's context window is not known.\n"
        ),
    };
    out.push_str("\n| What | Tokens, about |\n|---|---:|\n");
    for (what, bytes) in rows.into_iter().filter(|(_, bytes)| *bytes > 0) {
        out.push_str(&format!("| {what} | {} |\n", to_tokens(bytes)));
    }
    items.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
    if !items.is_empty() {
        out.push_str("\nThe largest items:\n\n");
        for (bytes, what) in items.iter().take(LARGEST) {
            out.push_str(&format!("- {}: {}\n", to_tokens(*bytes), code(what)));
        }
    }
    out.push_str("\n`/compact` replaces the older part by a summary.");
    out
}

/// Outside text (a path, a message) as one short line of Markdown code, so none of it
/// is read as Markdown.
fn code(text: &str) -> String {
    let mut line: String = text
        .chars()
        .map(|c| match c {
            '`' => '\'',
            c if c.is_whitespace() || c.is_control() => ' ',
            c => c,
        })
        .take(MAX_LABEL + 1)
        .collect();
    if line.chars().count() > MAX_LABEL {
        line.pop();
        line.push('…');
    }
    format!("`{}`", line.trim())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::session::ToolCallRecord;

    fn read(id: &str, path: &str, bytes: usize) -> [Event; 2] {
        [
            Event::AssistantMessage {
                text: String::new(),
                tool_calls: vec![ToolCallRecord {
                    id: id.into(),
                    name: "read_file".into(),
                    input: json!({ "path": path }),
                }],
            },
            Event::ToolResult {
                id: id.into(),
                content: "x".repeat(bytes),
                is_error: false,
            },
        ]
    }

    #[test]
    fn the_largest_items_are_named_and_the_window_is_shown() {
        let mut events = vec![Event::UserMessage {
            text: "Look at\n`both` files".into(),
        }];
        events.extend(read("1", "small.rs", 300));
        events.extend(read("2", "large.rs", 9_000));
        let report = report(&events, 900, &Registry::builtin(), 600, Some(100_000));
        assert!(report.contains("of 100000 tokens"), "{report}");
        assert!(report.contains("| Instructions | 300 |"), "{report}");
        let items = report.split("largest items").nth(1).unwrap();
        let (large, small) = (items.find("large.rs"), items.find("small.rs"));
        assert!(large.unwrap() < small.unwrap(), "{items}");
        assert!(
            items.contains("`Your message: Look at 'both' files`"),
            "{items}"
        );
        assert!(!report.contains("Summary of"), "nothing was summarized");
    }

    #[test]
    fn what_was_summarized_counts_as_the_summary_only() {
        let mut events = Vec::from(read("1", "old.rs", 9_000));
        events.push(Event::Compacted {
            summary: "s".repeat(300),
            kept_from: 2,
            context_tokens: 700,
        });
        let report = report(&events, 0, &Registry::builtin(), 0, None);
        assert!(report.contains("about **700 tokens**"), "{report}");
        assert!(report.contains("| Summary of the earlier conversation | 100 |"));
        assert!(!report.contains("old.rs"), "{report}");
    }

    #[test]
    fn a_long_message_is_cut() {
        assert_eq!(code(&"é".repeat(500)).chars().count(), MAX_LABEL + 3);
    }
}
