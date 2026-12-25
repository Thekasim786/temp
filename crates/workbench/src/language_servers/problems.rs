//! Every problem the servers reported, across all files, for the Problems panel.
//!
//! Open files take their problems from the buffer, where edits keep moving them, so a
//! row points at the buffer's list and reads the current position when it is drawn.
//! Closed files keep the server's positions until they are opened.
//!
//! What tasks found in their output is listed too, where the task said it is, unless a
//! server reports the same problem. It stays until the task runs again.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use editor::{Buffer, Severity};
use gpui::{App, Context, SharedString, WeakEntity};
use lsp::lsp_types;
use lsp::position::Encoding;
use tasks::matcher::{self, Found};

use super::{LanguageServers, severity_of};

/// Most problems listed; past this the panel says how many more there are.
pub const MAX_LISTED: usize = 20_000;
/// Longest message shown on a row (the first line of it).
const MAX_MESSAGE: usize = 400;

/// One file's problems, worst kind counted.
pub struct FileProblems {
    pub path: PathBuf,
    pub problems: Vec<Problem>,
}

pub struct Problem {
    pub severity: Severity,
    /// The first line of the message.
    pub message: SharedString,
    pub source: Option<SharedString>,
    pub code: Option<SharedString>,
    pub at: ProblemAt,
}

#[derive(Clone)]
pub enum ProblemAt {
    /// In an open document: the index into its buffer's problems, which edits keep
    /// in place. `line` and `col` (0-based, chars) are where it was when listed.
    Open {
        buffer: WeakEntity<Buffer>,
        index: usize,
        line: usize,
        col: usize,
    },
    /// In a file that is not open, as the server placed it.
    Closed {
        range: lsp_types::Range,
        encoding: Encoding,
    },
}

/// All problems, files sorted by path, and how many were left out past
/// [`MAX_LISTED`]. Hints are not listed (they are suggestions, shown in the editor).
pub struct Snapshot {
    pub files: Vec<FileProblems>,
    pub left_out: usize,
}

/// A problem in a task's output, and its file.
pub(super) type TaskProblem = (PathBuf, Found);

fn task_severity(found: &Found) -> Severity {
    match found.severity {
        matcher::Severity::Error => Severity::Error,
        matcher::Severity::Warning => Severity::Warning,
        matcher::Severity::Info => Severity::Information,
    }
}

impl LanguageServers {
    /// Replaces what task `label` found in its output.
    pub fn set_task_problems(
        &mut self,
        label: &str,
        problems: Vec<TaskProblem>,
        cx: &mut Context<Self>,
    ) {
        let old = self.task_problems.get(label).map_or(&[][..], Vec::as_slice);
        if old == problems {
            return;
        }
        if problems.is_empty() {
            self.task_problems.remove(label);
        } else {
            self.task_problems.insert(label.to_owned(), problems);
        }
        self.count_task_problems();
        self.problems_generation += 1;
        cx.notify();
    }

    /// Forgets what tasks found (another folder was opened).
    pub fn clear_task_problems(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.task_problems).is_empty() {
            self.count_task_problems();
            self.problems_generation += 1;
            cx.notify();
        }
    }

    /// The tasks' problems no server reports, each once.
    fn own_task_problems(&self) -> impl Iterator<Item = &TaskProblem> {
        let mut seen = HashSet::new();
        self.task_problems
            .values()
            .flatten()
            .filter(move |(path, f)| {
                seen.insert((path, f.line, f.column, &f.message)) && !self.is_published(path, f)
            })
    }

    fn is_published(&self, path: &Path, found: &Found) -> bool {
        self.published.get(path).is_some_and(|lists| {
            lists.iter().flat_map(|p| &p.diagnostics).any(|d| {
                d.range.start.line == found.line
                    && d.message.lines().next().map(str::trim) == Some(found.message.as_str())
            })
        })
    }

    pub(super) fn count_task_problems(&mut self) {
        if self.task_problems.is_empty() {
            self.task_totals = (0, 0);
            return;
        }
        let count = |severity: matcher::Severity| {
            let all = self.own_task_problems();
            all.filter(|(_, f)| f.severity == severity).count()
        };
        self.task_totals = (
            count(matcher::Severity::Error),
            count(matcher::Severity::Warning),
        );
    }

    /// Changes whenever the set of problems (or where they come from) changes.
    pub fn problems_generation(&self) -> u64 {
        self.problems_generation
    }

    pub fn problems(&self, cx: &App) -> Snapshot {
        let mut from_tasks: Vec<&TaskProblem> = self.own_task_problems().collect();
        from_tasks.sort_by(|a, b| (&a.0, a.1.line, a.1.column).cmp(&(&b.0, b.1.line, b.1.column)));
        let paths: BTreeSet<&PathBuf> = (self.published.keys())
            .chain(from_tasks.iter().map(|t| &t.0))
            .collect();
        let mut files = Vec::with_capacity(paths.len());
        let mut listed = 0;
        let mut left_out = 0;
        for path in paths {
            let published = self.published.get(path);
            let open = self
                .by_path
                .get(path)
                .and_then(|id| self.docs.get(id))
                .and_then(|doc| Some((doc.buffer.clone(), doc.buffer.upgrade()?)));
            let mut problems = Vec::new();
            match (published, open) {
                (Some(_), Some((weak, buffer))) => {
                    let buffer = buffer.read(cx);
                    let rope = &buffer.doc().rope;
                    for (index, d) in buffer.diagnostics().iter().enumerate() {
                        if d.severity == Severity::Hint {
                            continue;
                        }
                        if listed >= MAX_LISTED {
                            left_out += 1;
                            continue;
                        }
                        listed += 1;
                        let start = d.range.start.min(rope.len_chars());
                        let line = rope.char_to_line(start);
                        problems.push(Problem {
                            severity: d.severity,
                            message: first_line(&d.message),
                            source: d.source.clone(),
                            code: d.code.clone(),
                            at: ProblemAt::Open {
                                buffer: weak.clone(),
                                index,
                                line,
                                col: start - rope.line_to_char(line),
                            },
                        });
                    }
                }
                (Some(published), None) => {
                    let mut list: Vec<(&lsp_types::Diagnostic, Encoding)> = (published.iter())
                        .flat_map(|p| {
                            let encoding = self.encoding_of(p.server);
                            p.diagnostics.iter().map(move |d| (d, encoding))
                        })
                        .filter(|(d, _)| severity_of(d) != Severity::Hint)
                        .collect();
                    list.sort_by_key(|(d, _)| (d.range.start.line, d.range.start.character));
                    for (d, encoding) in list {
                        if listed >= MAX_LISTED {
                            left_out += 1;
                            continue;
                        }
                        listed += 1;
                        problems.push(Problem {
                            severity: severity_of(d),
                            message: first_line(&d.message),
                            source: d.source.as_deref().map(short),
                            code: d.code.as_ref().map(|c| match c {
                                lsp_types::NumberOrString::Number(n) => n.to_string().into(),
                                lsp_types::NumberOrString::String(s) => short(s),
                            }),
                            at: ProblemAt::Closed {
                                range: d.range,
                                encoding,
                            },
                        });
                    }
                }
                (None, _) => {}
            }
            let from = from_tasks.partition_point(|t| t.0 < *path);
            for (_, f) in from_tasks[from..].iter().take_while(|t| t.0 == *path) {
                if listed >= MAX_LISTED {
                    left_out += 1;
                    continue;
                }
                listed += 1;
                let at = lsp_types::Position::new(f.line, f.column);
                problems.push(Problem {
                    severity: task_severity(f),
                    message: first_line(&f.message),
                    source: f.source.as_deref().map(short),
                    code: f.code.as_deref().map(short),
                    at: ProblemAt::Closed {
                        range: lsp_types::Range::new(at, at),
                        encoding: Encoding::Utf32,
                    },
                });
            }
            if !problems.is_empty() {
                files.push(FileProblems {
                    path: path.clone(),
                    problems,
                });
            }
        }
        Snapshot { files, left_out }
    }
}

/// The first line of a message, cut to [`MAX_MESSAGE`] chars.
fn first_line(message: &str) -> SharedString {
    let line = message.lines().next().unwrap_or("").trim_end();
    let mut out: String = line.chars().take(MAX_MESSAGE).collect();
    if out.len() < line.len() {
        out.push('\u{2026}');
    }
    out.into()
}

fn short(s: &str) -> SharedString {
    s.chars().take(64).collect::<String>().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_keep_their_first_line_only() {
        assert_eq!(
            first_line("mismatched types\nexpected i32"),
            "mismatched types"
        );
        assert_eq!(first_line("unused variable"), "unused variable");
        assert_eq!(first_line(""), "");
        let long = "x".repeat(MAX_MESSAGE + 10);
        let cut = first_line(&long);
        assert_eq!(cut.chars().count(), MAX_MESSAGE + 1);
        assert!(cut.ends_with('\u{2026}'));
    }
}
