//! Files read and written for an agent (ACP `fs/read_text_file` and
//! `fs/write_text_file`).
//!
//! - **Inside the folder only.** Every path is checked with [`fileops::Confined`]:
//!   inside the open folder with links resolved, no `..`, and never inside `.git` or
//!   `.knurl` for a write.
//! - **Through the editor.** A file open in a tab is read from the editor, unsaved
//!   changes included, and written there as one undo step, then saved. If the tab has
//!   unsaved changes of the user's, the write is refused rather than mixing them in.
//! - **Otherwise on disk,** keeping the file's encoding, byte-order mark and line
//!   endings, with an atomic write; a file whose bytes do not decode cleanly is not
//!   rewritten.
//!
//! Path checks and disk access run on background threads.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{AppContext, Context, Task, Window};
use jsonrpc::ResponseError;
use text::{Document, Rope};

use super::Workspace;

/// Largest file read or written for an agent.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

const INVALID_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;

fn refused(message: impl Into<String>) -> ResponseError {
    ResponseError::new(INVALID_PARAMS, message)
}

fn failed(message: impl Into<String>) -> ResponseError {
    ResponseError::new(INTERNAL, message)
}

fn not_found(path: &Path) -> ResponseError {
    ResponseError::new(
        acp::connection::RESOURCE_NOT_FOUND,
        format!("{} does not exist", path.display()),
    )
}

/// Text from an agent with `\r\n` and lone `\r` turned into `\n`, as the editor keeps
/// text (a file's own line endings are put back when it is saved).
fn to_lf(text: &str) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_owned()
    }
}

impl Workspace {
    /// Opens `path` (checked by the caller) at `line` (1-based; 0 or none: the top).
    pub(crate) fn open_path_at(
        &mut self,
        path: &Path,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_then(path, window, cx, move |this, window, cx| {
            if let (Some(line), Some(editor)) = (line.filter(|l| *l > 0), this.active_editor(cx)) {
                editor.update(cx, |e, cx| e.go_to_line(line as usize, None, window, cx));
            }
        });
    }

    /// The text of `path` for an agent, lines `line..line + limit` (1-based).
    pub(crate) fn agent_read(
        &self,
        rules: Arc<fileops::Confined>,
        path: PathBuf,
        line: Option<u32>,
        limit: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<String, ResponseError>> {
        cx.spawn_in(window, async move |this, cx| {
            let input = path.to_string_lossy().into_owned();
            let path = cx
                .background_spawn(async move { rules.resolve(&input) })
                .await
                .map_err(refused)?;
            let open = this
                .update(cx, |this, cx| {
                    this.editor_for_path(&path, cx)
                        .map(|editor| editor.read(cx).rope().clone())
                })
                .map_err(|_| failed("the window closed"))?;
            let window_of = move |rope: Rope| {
                let text = rope.to_string();
                acp::files::line_window(&text, line, limit).to_owned()
            };
            if let Some(rope) = open {
                // The same limit as for a file on disk: an open document can be larger.
                if rope.len_bytes() as u64 > MAX_FILE_BYTES {
                    return Err(refused(format!("{} is larger than 16 MB", path.display())));
                }
                return Ok(cx.background_spawn(async move { window_of(rope) }).await);
            }
            cx.background_spawn(async move {
                let metadata = std::fs::metadata(&path).map_err(|_| not_found(&path))?;
                if !metadata.is_file() {
                    return Err(refused(format!("{} is not a file", path.display())));
                }
                if metadata.len() > MAX_FILE_BYTES {
                    return Err(refused(format!("{} is larger than 16 MB", path.display())));
                }
                let doc = Document::open(&path)
                    .map_err(|e| failed(format!("{}: {e:#}", path.display())))?;
                Ok(window_of(doc.rope))
            })
            .await
        })
    }

    /// Writes `content` to `path` for an agent, creating the file if needed.
    pub(crate) fn agent_write(
        &self,
        rules: Arc<fileops::Confined>,
        path: PathBuf,
        content: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), ResponseError>> {
        cx.spawn_in(window, async move |this, cx| {
            if content.len() as u64 > MAX_FILE_BYTES {
                return Err(refused("the content is larger than 16 MB"));
            }
            let input = path.to_string_lossy().into_owned();
            let root = rules.root().to_path_buf();
            let path = cx
                .background_spawn(async move { rules.resolve_for_write(&input) })
                .await
                .map_err(refused)?;
            let content = to_lf(&content);

            // Open in a tab: one undo step in the editor, then saved.
            let in_editor = this
                .update_in(cx, |this, window, cx| {
                    let editor = this.editor_for_path(&path, cx)?;
                    Some(editor.update(cx, |editor, cx| {
                        if editor.doc(cx).dirty {
                            return Err(refused(format!(
                                "{} has unsaved changes in the editor; the user must save or discard them first",
                                path.display()
                            )));
                        }
                        let new = Rope::from_str(&content);
                        if let Some(edit) = text::ops::diff(editor.rope(), &new) {
                            let version = editor.version();
                            editor.apply_edits(&[edit], version, window, cx);
                        }
                        if editor.save_if_dirty(cx) {
                            return Err(failed(format!("{} could not be saved", path.display())));
                        }
                        Ok(())
                    }))
                })
                .map_err(|_| failed("the window closed"))?;
            if let Some(result) = in_editor {
                return result;
            }

            cx.background_spawn(async move { write_on_disk(&root, &path, &content) })
                .await
        })
    }
}

/// Replaces or creates `path` with `content` (LF line breaks), keeping an existing
/// file's encoding, byte-order mark and line endings.
fn write_on_disk(root: &Path, path: &Path, content: &str) -> Result<(), ResponseError> {
    let shown = path.display();
    let exists = path.symlink_metadata().is_ok();
    let mut doc = if exists {
        if !path.is_file() {
            return Err(refused(format!("{shown} is not a file")));
        }
        let doc = Document::open(path).map_err(|e| failed(format!("{shown}: {e:#}")))?;
        if doc.lossy {
            return Err(refused(format!(
                "{shown} has bytes that are not valid {}; it was not rewritten",
                doc.encoding.name()
            )));
        }
        doc
    } else {
        fileops::create_file_at(root, path)
            .map_err(|e| failed(format!("{shown} cannot be created: {e:#}")))?;
        Document::empty()
    };
    doc.rope = Rope::from_str(content);
    doc.dirty = true;
    if let Err(e) = doc.save_to(path) {
        if !exists {
            // Do not leave the empty new file behind.
            let _ = std::fs::remove_file(path);
        }
        return Err(failed(format!("{shown} could not be saved: {e:#}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_become_lf() {
        assert_eq!(to_lf("a\r\nb\rc\n"), "a\nb\nc\n");
        assert_eq!(to_lf("plain\n"), "plain\n");
    }

    #[test]
    fn disk_writes_keep_line_endings_and_refuse_bad_bytes() {
        let dir = std::env::temp_dir().join(format!("agent-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();

        let crlf = root.join("crlf.txt");
        std::fs::write(&crlf, "one\r\ntwo\r\n").unwrap();
        write_on_disk(&root, &crlf, "one\nthree\n").unwrap();
        assert_eq!(std::fs::read(&crlf).unwrap(), b"one\r\nthree\r\n");

        let new = root.join("sub").join("new.txt");
        write_on_disk(&root, &new, "hi\n").unwrap();
        assert!(
            String::from_utf8(std::fs::read(&new).unwrap())
                .unwrap()
                .starts_with("hi")
        );

        // UTF-16 with an unpaired surrogate: it cannot be decoded and written back as is.
        let bad = root.join("bad.txt");
        let bytes = b"\xff\xfea\x00\x00\xd8b\x00";
        std::fs::write(&bad, bytes).unwrap();
        assert!(write_on_disk(&root, &bad, "replaced\n").is_err());
        assert_eq!(std::fs::read(&bad).unwrap(), bytes);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
