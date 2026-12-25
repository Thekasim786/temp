//! Git blame for the active editor: who last changed the cursor's line, shown after
//! the line (`git.blame.editorDecoration.enabled`) and in the status bar
//! (`git.blame.statusBarItem.enabled`).
//!
//! Blame runs in the background for the active file only, a moment after its text
//! stops changing and again when HEAD moves; the result is kept per line as an index
//! into one short text per commit. The notes show only while they describe the
//! current text exactly, so a line being edited never shows a stale author.
//!
//! Clicking the status bar item (or Git: Open the Commit That Last Changed This Line)
//! shows what that commit changed in the file.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use editor::{Editor, LineNotes};
use git::RepoPath;
use git::history::BlameCommit;
use gpui::{Context, Entity, EntityId, SharedString, Task, WeakEntity, Window};

use super::Workspace;

/// How long the text must rest before it is blamed.
const BLAME_DELAY: Duration = Duration::from_millis(600);
/// Characters of a commit summary shown after the line.
const SUMMARY_CHARS: usize = 60;

static INLINE: AtomicBool = AtomicBool::new(true);
static STATUS_ITEM: AtomicBool = AtomicBool::new(true);

/// Applies the blame settings from settings.json.
pub fn apply_settings(settings: &settings::Settings) {
    INLINE.store(settings.git_blame_editor_decoration(), Ordering::Relaxed);
    STATUS_ITEM.store(settings.git_blame_status_bar_item(), Ordering::Relaxed);
}

/// Blame shown after the cursor's line.
pub fn inline_enabled() -> bool {
    INLINE.load(Ordering::Relaxed)
}

/// Blame shown in the status bar.
pub fn status_item_enabled() -> bool {
    STATUS_ITEM.load(Ordering::Relaxed)
}

/// What is blamed now.
#[derive(Default)]
pub(super) struct BlameState {
    editor: Option<WeakEntity<Editor>>,
    /// The document, its version, HEAD and whether notes show inline, last asked for.
    key: Option<(EntityId, u64, Option<String>, bool)>,
    /// The commits the editor's notes point into, set with them.
    commits: Option<Arc<[BlameCommit]>>,
    _task: Option<Task<()>>,
}

impl Workspace {
    /// Keeps the active editor's blame current (called on every render: cheap when
    /// nothing changed).
    pub(super) fn sync_blame(&mut self, cx: &mut Context<Self>) {
        let inline = inline_enabled();
        let editor = (inline || status_item_enabled())
            .then(|| self.active_tab().editor().cloned())
            .flatten();
        let same = match (&self.blame.editor, &editor) {
            (Some(old), Some(new)) => old.entity_id() == new.entity_id(),
            (None, None) => true,
            _ => false,
        };
        if !same {
            if let Some(old) = self.blame.editor.take().and_then(|e| e.upgrade()) {
                old.update(cx, |e, cx| e.set_line_notes(None, cx));
            }
            self.blame = BlameState {
                editor: editor.as_ref().map(Entity::downgrade),
                ..BlameState::default()
            };
        }
        let Some(editor) = editor else {
            return;
        };
        let buffer = editor.read(cx).buffer().clone();
        let version = buffer.read(cx).version();
        let head = self.source_control.read(cx).head_oid().map(str::to_string);
        let key = (buffer.entity_id(), version, head, inline);
        if self.blame.key.as_ref() == Some(&key) {
            return;
        }
        self.blame.key = Some(key);
        let weak = editor.downgrade();
        self.blame._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BLAME_DELAY).await;
            let Ok(request) = this.update(cx, |this, cx| {
                this.source_control
                    .update(cx, |scm, cx| scm.blame(&buffer, cx))
            }) else {
                return;
            };
            let blame = match request {
                Some((version, task)) => task.await.ok().map(|b| {
                    let notes = notes(&b, version, inline);
                    (notes, Arc::<[BlameCommit]>::from(b.commits))
                }),
                None => None,
            };
            let (notes, commits) = blame.unzip();
            // The notes and the commits they point into change together.
            this.update(cx, |this, _| this.blame.commits = commits).ok();
            weak.update(cx, |e, cx| e.set_line_notes(notes, cx)).ok();
        }));
    }

    /// The status bar's blame for the cursor's line.
    pub(super) fn blame_status(
        &self,
        editor: &Entity<Editor>,
        cx: &gpui::App,
    ) -> Option<SharedString> {
        if !status_item_enabled() {
            return None;
        }
        editor
            .read(cx)
            .current_line_note()
            .map(|(_, _, short)| short.clone())
    }

    /// Shows what the commit that last changed the cursor's line changed in its file
    /// (the file's own changes, for a line not committed yet).
    pub(super) fn open_blame_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_tab().editor().cloned() else {
            return self.show_message("Open a file to see who changed its lines.".into(), cx);
        };
        let index = editor.read(cx).current_line_note().map(|(i, ..)| i);
        let commit = index.and_then(|i| self.blame.commits.as_ref()?.get(i).cloned());
        let Some(commit) = commit else {
            let why = if inline_enabled() || status_item_enabled() {
                "Blame for this line isn't ready: it shows a moment after the text stops changing, for files Git tracks."
            } else {
                "Turn on Git blame (Git: Toggle Git Blame Status Bar Item) to use this."
            };
            return self.show_message(why.into(), cx);
        };
        if commit.is_uncommitted() {
            return self.open_change_or_file(false, window, cx);
        }
        let scm = self.source_control.read(cx);
        let path = commit.path.clone().or_else(|| {
            let file = editor.read(cx).buffer().read(cx).doc().path.clone()?;
            RepoPath::from_path(scm.repo_root()?, &file)
        });
        let change = path.and_then(|path| {
            let before = commit.previous.as_ref().map(|(oid, p)| (oid.as_str(), p));
            scm.commit_change(&commit.oid, before, &path)
        });
        match change {
            Some((path, compare)) => self.open_change(path, compare, window, cx),
            None => self.show_message("This commit's file name can't be shown here.".into(), cx),
        }
    }

    /// Turns blame after the line, or in the status bar, on or off, and remembers it.
    pub(super) fn toggle_blame(&mut self, inline: bool, cx: &mut Context<Self>) {
        let flag = if inline { &INLINE } else { &STATUS_ITEM };
        let on = !flag.load(Ordering::Relaxed);
        flag.store(on, Ordering::Relaxed);
        self.save_setting(
            move |s| {
                if inline {
                    s.set_git_blame_editor_decoration(on)
                } else {
                    s.set_git_blame_status_bar_item(on)
                }
            },
            cx,
        );
        let what = if inline {
            "after the line"
        } else {
            "in the status bar"
        };
        self.show_message(
            format!("Git blame {what}: {}.", if on { "on" } else { "off" }),
            cx,
        );
        cx.notify();
    }
}

/// The notes for `blame` (of document version `version`).
fn notes(blame: &git::history::Blame, version: u64, inline: bool) -> LineNotes {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let (texts, short): (Vec<SharedString>, Vec<SharedString>) = blame
        .commits
        .iter()
        .map(|c| {
            if c.is_uncommitted() {
                let text: SharedString = "Uncommitted changes".into();
                return (text.clone(), text);
            }
            let short = format!("{}, {}", c.author, git::history::relative_time(c.time, now));
            let mut summary: String = c.summary.chars().take(SUMMARY_CHARS).collect();
            if c.summary.chars().count() > SUMMARY_CHARS {
                summary.push('\u{2026}');
            }
            (format!("{short} \u{2022} {summary}").into(), short.into())
        })
        .unzip();
    LineNotes {
        version,
        lines: Arc::from(blame.lines.as_slice()),
        texts: texts.into(),
        short: short.into(),
        inline,
    }
}
