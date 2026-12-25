//! Conversations Claude Code saved for a folder: listed so one can be resumed
//! (`claude --resume <id>`), and read so what was said is shown again first.
//!
//! Claude Code keeps each conversation as JSON lines in
//! `<config>/projects/<folder>/<session id>.jsonl`, where `<config>` is
//! `CLAUDE_CONFIG_DIR` or `~/.claude` and `<folder>` is the working folder's path with
//! every character other than an ASCII letter or digit replaced by `-`. That is Claude
//! Code's own storage, not a documented interface, so it is only ever read, every
//! field is checked, and whatever is not understood is skipped: at worst a
//! conversation is listed without its title, or shown with less of its past.
//!
//! - **Bounded:** listing looks at the [`MAX_LISTED`] newest files of at most
//!   [`MAX_DIR_ENTRIES`], reading [`TITLE_READ`] bytes from each end of each. Showing a
//!   conversation reads at most its last [`MAX_READ`] bytes (they can grow to hundreds
//!   of megabytes); anything earlier is said to be left out.
//! - **The conversation as it stands:** messages form a tree (rewinding branches it),
//!   so the one shown is the path back from the newest message, not every line.
//! - **What the user wrote, not what was added to it:** Claude Code's own additions
//!   (meta messages, `<system-reminder>` and IDE context blocks) are left out, and
//!   notes for attached files and selections ([`crate::notes`]) are shown as
//!   attachments again.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use acp::types::{SessionUpdate, ToolCallStatus, ToolCallUpdate};
use serde_json::{Map, Value};

use crate::decode::{Decoder, Event};
use crate::notes;

/// Conversations listed for a folder (the newest).
pub const MAX_LISTED: usize = 20;
/// Entries of a folder looked at.
pub const MAX_DIR_ENTRIES: usize = 10_000;
/// Bytes read from the start and from the end of a file for its title.
pub const TITLE_READ: u64 = 64 * 1024;
/// Bytes read of a conversation shown again (its end).
pub const MAX_READ: u64 = 16 * 1024 * 1024;
/// Characters kept of a title.
const MAX_TITLE: usize = 200;

/// Blocks Claude Code adds to the user's messages; they are not what the user wrote.
const ADDED_TAGS: &[&str] = &[
    "system-reminder",
    "ide_selection",
    "ide_opened_file",
    "ide_diagnostics",
    "command-name",
    "command-message",
    "command-args",
    "local-command-stdout",
    "local-command-stderr",
    "local-command-caveat",
    "task-notification",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "user-memory-input",
];

/// A conversation that can be resumed.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    /// Its session id, checked by [`is_session_id`].
    pub id: String,
    /// Claude Code's title for it, or the user's last or first message.
    pub title: String,
    pub modified: SystemTime,
}

/// Something attached to an earlier message.
#[derive(Clone, Debug, PartialEq)]
pub struct Attached {
    pub label: String,
    pub selection: bool,
}

/// One thing said earlier in a conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Past {
    /// The user's message.
    User {
        text: String,
        attached: Vec<Attached>,
    },
    /// The rest, as during a turn: answers, thinking, tool calls and their results,
    /// plans, and notices.
    Event(Event),
}

/// A conversation read to be shown again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub items: Vec<Past>,
    /// Earlier messages were left out (the file is longer than [`MAX_READ`]).
    pub cut: bool,
}

/// Whether `id` is a session id as Claude Code writes them (a UUID), and so safe to
/// use as a file name and to pass to `--resume`.
pub fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Claude Code's configuration folder: `CLAUDE_CONFIG_DIR` from `env` (the agent's
/// own settings), else from this process's environment, else `~/.claude`.
pub fn config_dir(env: &[(String, String)], home: Option<&Path>) -> Option<PathBuf> {
    let set = env
        .iter()
        .rev()
        .find(|(k, _)| k == "CLAUDE_CONFIG_DIR")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("CLAUDE_CONFIG_DIR").ok())
        .filter(|v| !v.trim().is_empty());
    match set {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|h| h.join(".claude")),
    }
}

/// The folder name Claude Code uses for working folder `root`. Characters are
/// replaced per UTF-16 unit, as Claude Code (JavaScript) does.
fn folder_name(root: &Path) -> String {
    let mut name = String::new();
    for c in root.to_string_lossy().chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                name.push('-');
            }
        }
    }
    name
}

/// The folder holding `root`'s conversations, if there is one. The name is compared
/// without regard to case, since a drive letter may be written either way.
pub fn folder(config: &Path, root: &Path) -> Option<PathBuf> {
    let name = folder_name(root);
    let projects = config.join("projects");
    let exact = projects.join(&name);
    if exact.is_dir() {
        return Some(exact);
    }
    std::fs::read_dir(&projects)
        .ok()?
        .take(MAX_DIR_ENTRIES)
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&name))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
}

/// The newest conversations in `folder` that have something in them, newest first.
pub fn list(folder: &Path) -> Vec<Saved> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, PathBuf, String)> = entries
        .take(MAX_DIR_ENTRIES)
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = name.strip_suffix(".jsonl")?;
            if !is_session_id(id) {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((meta.modified().ok()?, e.path(), id.to_owned()))
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.truncate(MAX_LISTED);
    files
        .into_iter()
        .filter_map(|(modified, path, id)| {
            let title = title(&path)?;
            Some(Saved {
                id,
                title,
                modified,
            })
        })
        .collect()
}

/// A conversation's title: Claude Code's own (the newest), else the user's last
/// prompt, else their first message. `None` if none is found.
fn title(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let tail = read_at(&mut file, len.saturating_sub(TITLE_READ), TITLE_READ).ok()?;
    let mut last_prompt = None;
    for m in lines(&tail, len > TITLE_READ).rev() {
        match str_of(&m, "type") {
            Some("ai-title") => {
                if let Some(t) = str_of(&m, "aiTitle") {
                    return Some(one_line(t));
                }
            }
            Some("summary") => {
                if let Some(t) = str_of(&m, "summary") {
                    return Some(one_line(t));
                }
            }
            Some("last-prompt") if last_prompt.is_none() => {
                last_prompt = str_of(&m, "lastPrompt").map(one_line);
            }
            _ => {}
        }
    }
    if last_prompt.is_some() {
        return last_prompt;
    }
    let head = read_at(&mut file, 0, TITLE_READ).ok()?;
    lines(&head, false)
        .filter(is_shown_user)
        .find_map(|m| user_message(&m).map(|(text, _)| one_line(&text)))
        .filter(|t| !t.is_empty())
}

/// Reads conversation `id` in `folder` to show it again. `root` is the working folder
/// (tool calls name paths relative to it).
pub fn load(folder: &Path, id: &str, root: &Path) -> Result<History, String> {
    if !is_session_id(id) {
        return Err("That is not a Claude Code conversation.".into());
    }
    let path = folder.join(format!("{id}.jsonl"));
    let mut file =
        File::open(&path).map_err(|e| format!("The conversation could not be read: {e}"))?;
    let len = file
        .metadata()
        .map_err(|e| format!("The conversation could not be read: {e}"))?
        .len();
    let start = len.saturating_sub(MAX_READ);
    let bytes = read_at(&mut file, start, MAX_READ)
        .map_err(|e| format!("The conversation could not be read: {e}"))?;
    Ok(replay(&bytes, start > 0, root))
}

/// The conversation in `bytes` (JSON lines; with `partial`, the first line is cut and
/// skipped), from its newest message back.
fn replay(bytes: &[u8], partial: bool, root: &Path) -> History {
    let messages: Vec<Map<String, Value>> = lines(bytes, partial).collect();
    let by_uuid: HashMap<&str, usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| Some((str_of(m, "uuid")?, i)))
        .collect();
    let newest = messages
        .iter()
        .rposition(|m| matches!(str_of(m, "type"), Some("user" | "assistant")) && !is_sidechain(m));
    let mut chain = Vec::new();
    let mut cut = partial;
    if let Some(mut i) = newest {
        cut = false;
        loop {
            chain.push(i);
            // A cycle cannot be longer than the messages there are.
            if chain.len() > messages.len() {
                break;
            }
            match str_of(&messages[i], "parentUuid") {
                Some(parent) => match by_uuid.get(parent) {
                    Some(&p) => i = p,
                    None => {
                        // Its parent is in the part that was not read.
                        cut = partial;
                        break;
                    }
                },
                None => break,
            }
        }
    }
    chain.reverse();

    let mut decoder = Decoder::new(root.to_path_buf());
    let mut items = Vec::new();
    for &i in &chain {
        let m = &messages[i];
        match str_of(m, "type") {
            Some("assistant") if !is_sidechain(m) => {
                items.extend(decoder.replay(m).into_iter().map(Past::Event));
            }
            Some("user") if is_shown_user(m) => {
                if m.get("isCompactSummary") == Some(&Value::Bool(true)) {
                    items.push(Past::Event(Event::Notice {
                        text: "Claude Code summarized the conversation before this point.".into(),
                        error: false,
                    }));
                    continue;
                }
                // Tool results complete their calls.
                items.extend(decoder.replay(m).into_iter().map(Past::Event));
                if let Some((text, attached)) = user_message(m) {
                    decoder.user_spoke();
                    if text.starts_with("[Request interrupted") {
                        items.push(Past::Event(Event::Notice {
                            text: "Stopped.".into(),
                            error: false,
                        }));
                    } else {
                        items.push(Past::User { text, attached });
                    }
                }
            }
            _ => {}
        }
    }
    // Tool calls whose result never came did not finish.
    for id in decoder.unfinished_tools() {
        items.push(Past::Event(Event::Update(SessionUpdate::ToolCallUpdate(
            ToolCallUpdate {
                tool_call_id: id,
                status: Some(ToolCallStatus::Failed),
                ..Default::default()
            },
        ))));
    }
    History { items, cut }
}

/// A user message worth showing: not a subagent's, not one Claude Code added.
fn is_shown_user(m: &Map<String, Value>) -> bool {
    str_of(m, "type") == Some("user")
        && !is_sidechain(m)
        && m.get("isMeta") != Some(&Value::Bool(true))
        && m.get("isVisibleInTranscriptOnly") != Some(&Value::Bool(true))
}

fn is_sidechain(m: &Map<String, Value>) -> bool {
    m.get("isSidechain") == Some(&Value::Bool(true))
}

/// What the user wrote in message `m` and what they attached, if it has either.
fn user_message(m: &Map<String, Value>) -> Option<(String, Vec<Attached>)> {
    let content = m.get("message")?.as_object()?.get("content")?;
    let mut text = String::new();
    let mut attached = Vec::new();
    let mut take = |block: &str| {
        if is_added(block) {
            return;
        }
        if let Some((label, selection)) = notes::read(block) {
            attached.push(Attached {
                label: label.to_owned(),
                selection,
            });
        } else if text.is_empty() {
            text = block.trim().to_owned();
        } else {
            text.push_str("\n\n");
            text.push_str(block.trim());
        }
    };
    match content {
        Value::String(s) => take(s),
        Value::Array(blocks) => {
            for block in blocks.iter().filter_map(Value::as_object) {
                if str_of(block, "type") == Some("text")
                    && let Some(t) = str_of(block, "text")
                {
                    take(t);
                }
            }
        }
        _ => return None,
    }
    (!text.is_empty() || !attached.is_empty()).then_some((text, attached))
}

/// Whether `text` is a block Claude Code added (`<system-reminder>…`, IDE context).
fn is_added(text: &str) -> bool {
    let t = text.trim_start();
    let Some(rest) = t.strip_prefix('<') else {
        return false;
    };
    ADDED_TAGS.iter().any(|tag| {
        rest.strip_prefix(tag)
            .is_some_and(|after| after.starts_with('>') || after.starts_with(' '))
    })
}

fn one_line(text: &str) -> String {
    let line: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TITLE)
        .collect();
    line
}

/// The JSON objects in `bytes`, one per line; lines that are not objects are skipped.
fn lines(bytes: &[u8], partial: bool) -> impl DoubleEndedIterator<Item = Map<String, Value>> {
    let mut split: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    if partial && !split.is_empty() {
        split.remove(0);
    }
    split
        .into_iter()
        .filter_map(|line| match serde_json::from_slice(line) {
            Ok(Value::Object(m)) => Some(m),
            _ => None,
        })
        .collect::<Vec<_>>()
        .into_iter()
}

fn read_at(file: &mut File, start: u64, max: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn str_of<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::types::ContentBlock;
    use serde_json::json;

    fn agent_text(item: &Past) -> Option<String> {
        match item {
            Past::Event(Event::Update(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text { text },
            })) => Some(text.clone()),
            _ => None,
        }
    }

    const ID: &str = "dce61054-b33e-43c8-aebc-4111ebac09ee";

    fn jsonl(lines: &[Value]) -> Vec<u8> {
        let mut out = Vec::new();
        for l in lines {
            out.extend_from_slice(l.to_string().as_bytes());
            out.push(b'\n');
        }
        out
    }

    fn user(uuid: &str, parent: Option<&str>, content: Value) -> Value {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "isSidechain": false,
               "message": {"role": "user", "content": content}})
    }

    fn assistant(uuid: &str, parent: &str, content: Value) -> Value {
        json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "isSidechain": false,
               "message": {"id": format!("msg-{uuid}"), "role": "assistant", "content": content}})
    }

    fn users(h: &History) -> Vec<(String, Vec<Attached>)> {
        h.items
            .iter()
            .filter_map(|i| match i {
                Past::User { text, attached } => Some((text.clone(), attached.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn session_ids_are_uuids() {
        assert!(is_session_id(ID));
        for bad in [
            "",
            "../../etc/passwd",
            "dce61054-b33e-43c8-aebc-4111ebac09e",
            "dce61054_b33e-43c8-aebc-4111ebac09ee",
            "--resume-b33e-43c8-aebc-4111ebac09ee",
            "dce61054-b33e-43c8-aebc-4111ebac09eg",
        ] {
            assert!(!is_session_id(bad), "{bad}");
        }
    }

    #[test]
    fn folder_names_follow_claude_code() {
        let root = if cfg!(windows) {
            PathBuf::from("C:\\Users\\me\\my proj")
        } else {
            PathBuf::from("/home/me/my proj")
        };
        let name = folder_name(&root);
        if cfg!(windows) {
            assert_eq!(name, "C--Users-me-my-proj");
        } else {
            assert_eq!(name, "-home-me-my-proj");
        }
        // A character outside the BMP is two UTF-16 units.
        assert_eq!(folder_name(Path::new("a😀b")), "a--b");
    }

    #[test]
    fn a_conversation_is_replayed_along_its_current_branch() {
        let bytes = jsonl(&[
            json!({"type": "session-owner", "sessionId": ID}),
            user("u1", None, json!("Fix the bug")),
            assistant("a1", "u1", json!([{"type": "text", "text": "Looking."}])),
            assistant(
                "a2",
                "a1",
                json!([{"type": "tool_use", "id": "t1", "name": "Read",
                         "input": {"file_path": "/w/a.rs"}}]),
            ),
            user(
                "r1",
                Some("a2"),
                json!([{"type": "tool_result", "tool_use_id": "t1", "content": "fn x"}]),
            ),
            // An abandoned branch from a rewind.
            user("old", Some("r1"), json!("never mind")),
            assistant("a3", "r1", json!([{"type": "text", "text": "Fixed."}])),
        ]);
        let h = replay(&bytes, false, Path::new("/w"));
        assert!(!h.cut);
        assert_eq!(users(&h), vec![("Fix the bug".to_string(), vec![])]);
        let texts: Vec<String> = h.items.iter().filter_map(agent_text).collect();
        // The tool call between them makes these two separate answers.
        assert_eq!(texts, ["Looking.", "Fixed."]);
        // The tool call and its completion are both there.
        assert!(h.items.iter().any(|i| matches!(
            i,
            Past::Event(Event::Update(SessionUpdate::ToolCall(c))) if c.tool_call_id == "t1"
        )));
        assert!(h.items.iter().any(|i| matches!(
            i,
            Past::Event(Event::Update(SessionUpdate::ToolCallUpdate(u)))
                if u.tool_call_id == "t1" && u.status == Some(ToolCallStatus::Completed)
        )));
    }

    #[test]
    fn added_blocks_are_left_out_and_notes_become_attachments() {
        let bytes = jsonl(&[user(
            "u1",
            None,
            json!([
                {"type": "text", "text": "<ide_selection>The user selected x</ide_selection>"},
                {"type": "text", "text": "Explain this"},
                {"type": "text", "text": notes::selection("a.py:3-5", "python", "x = 1")},
                {"type": "text", "text": notes::file("src/b.rs")},
                {"type": "text", "text": "<system-reminder>\nsecret context\n</system-reminder>"},
            ]),
        )]);
        let h = replay(&bytes, false, Path::new("/w"));
        assert_eq!(
            users(&h),
            vec![(
                "Explain this".to_string(),
                vec![
                    Attached {
                        label: "a.py:3-5".into(),
                        selection: true
                    },
                    Attached {
                        label: "src/b.rs".into(),
                        selection: false
                    },
                ]
            )]
        );
    }

    #[test]
    fn meta_and_subagent_messages_are_left_out() {
        let mut meta = user("m", None, json!("Caveat: internal"));
        meta["isMeta"] = json!(true);
        let mut side = user("s", Some("m"), json!("subagent prompt"));
        side["isSidechain"] = json!(true);
        let bytes = jsonl(&[meta, side.clone(), user("u", Some("m"), json!("real"))]);
        let h = replay(&bytes, false, Path::new("/w"));
        assert_eq!(users(&h), vec![("real".to_string(), vec![])]);
    }

    #[test]
    fn unfinished_tools_are_failed_and_interruptions_are_stops() {
        let bytes = jsonl(&[
            user("u1", None, json!("Run it")),
            assistant(
                "a1",
                "u1",
                json!([{"type": "tool_use", "id": "t9", "name": "Bash",
                         "input": {"command": "sleep 100"}}]),
            ),
            user(
                "u2",
                Some("a1"),
                json!([{"type": "text", "text": "[Request interrupted by user]"}]),
            ),
        ]);
        let h = replay(&bytes, false, Path::new("/w"));
        assert!(h.items.iter().any(|i| matches!(
            i,
            Past::Event(Event::Notice { text, .. }) if text == "Stopped."
        )));
        assert!(matches!(
            h.items.last(),
            Some(Past::Event(Event::Update(SessionUpdate::ToolCallUpdate(u))))
                if u.tool_call_id == "t9" && u.status == Some(ToolCallStatus::Failed)
        ));
    }

    #[test]
    fn a_cut_file_says_so() {
        let mut bytes = b"{\"half a line".to_vec();
        bytes.push(b'\n');
        bytes.extend(jsonl(&[
            user("u2", Some("u1-not-read"), json!("second")),
            assistant("a2", "u2", json!([{"type": "text", "text": "ok"}])),
        ]));
        let h = replay(&bytes, true, Path::new("/w"));
        assert!(h.cut);
        assert_eq!(users(&h), vec![("second".to_string(), vec![])]);
        // Nothing understood at all.
        let h = replay(b"not json\n{}\n", false, Path::new("/w"));
        assert!(h.items.is_empty());
    }

    #[test]
    fn conversations_are_listed_with_titles_newest_first() {
        let dir = std::env::temp_dir().join(format!("claude-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let older = "11111111-1111-1111-1111-111111111111";
        let newer = "22222222-2222-2222-2222-222222222222";
        std::fs::write(
            dir.join(format!("{older}.jsonl")),
            jsonl(&[user("u", None, json!("first   question\nwith lines"))]),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            dir.join(format!("{newer}.jsonl")),
            jsonl(&[
                user("u", None, json!("hi")),
                json!({"type": "ai-title", "aiTitle": "Fix the parser", "sessionId": newer}),
            ]),
        )
        .unwrap();
        // Not conversations: an empty one, a stray file, a bad name.
        std::fs::write(dir.join("33333333-3333-3333-3333-333333333333.jsonl"), b"").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let saved = list(&dir);
        let titles: Vec<(&str, &str)> = saved
            .iter()
            .map(|s| (s.id.as_str(), s.title.as_str()))
            .collect();
        assert_eq!(
            titles,
            vec![
                (newer, "Fix the parser"),
                (older, "first question with lines")
            ]
        );
        let h = load(&dir, newer, Path::new("/w")).unwrap();
        assert_eq!(users(&h), vec![("hi".to_string(), vec![])]);
        assert!(load(&dir, "../../x", Path::new("/w")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
