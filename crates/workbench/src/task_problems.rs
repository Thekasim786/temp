//! Reads what a task prints, while it runs and once more when it has ended: the
//! problems go to the Problems view, and a background task that finished its first
//! round is reported ready.
//!
//! The terminal's text is read and matched on a background thread, at most a few times
//! a second and less often when that takes long; nothing runs while a task is silent.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use gpui::{App, AppContext, Entity, Subscription, Task};
use tasks::matcher::{self, Found, Matcher};

use crate::language_servers::LanguageServers;
use crate::terminal_view::TerminalView;

/// Shortest time between two looks at a task's output.
const PAUSE: Duration = Duration::from_millis(400);

/// What to look for in a task's output.
pub struct Watch {
    pub label: String,
    pub matchers: Vec<Matcher>,
    /// Where relative file names are looked up, in order.
    pub folders: Vec<PathBuf>,
}

/// Keeps a task's output watched; dropped with its terminal.
pub struct Watching {
    _changes: Subscription,
    _task: Task<()>,
}

/// The files that exist among those named in `found`.
fn place(found: Vec<Found>, folders: &[PathBuf]) -> Vec<(PathBuf, Found)> {
    let mut known: HashMap<(Option<String>, String), Option<PathBuf>> = HashMap::new();
    let mut placed = Vec::with_capacity(found.len());
    for f in found {
        let path = known
            .entry((f.base.clone(), f.file.clone()))
            .or_insert_with(|| {
                let base = f.base.as_deref().map(Path::new);
                (base.into_iter())
                    .chain(folders.iter().map(PathBuf::as_path))
                    .filter_map(|folder| matcher::resolve(&f.file, folder))
                    .find(|path| path.is_file())
            });
        if let Some(path) = path {
            placed.push((path.clone(), f));
        }
    }
    placed
}

/// Watches the task running in `view`. `ready` is told when it is a background task
/// that finished its first round, and dropped if it ends before.
pub fn watch(
    view: &Entity<TerminalView>,
    watch: Watch,
    ready: oneshot::Sender<()>,
    cx: &mut App,
) -> Watching {
    let (mut tell, mut told) = mpsc::channel(1);
    let changes = cx.observe(view, move |_, _| {
        // Full: it will look soon anyway.
        tell.try_send(()).ok();
    });
    report(&watch.label, Vec::new(), cx);
    let view = view.downgrade();
    let task = cx.spawn(async move |cx| {
        let mut ready = Some(ready);
        let mut seen = None;
        let mut pause = PAUSE;
        let watch = std::sync::Arc::new(watch);
        while told.next().await.is_some() {
            // The view also changes when nothing was printed (its cursor, its focus).
            let state = |cx: &App| {
                let view = view.upgrade()?;
                let view = view.read(cx);
                Some((view.printed(), view.exit_code().is_some()))
            };
            let Some((printed, mut ended)) = cx.update(|cx| state(cx)) else {
                return;
            };
            if seen == Some((printed, ended)) {
                continue;
            }
            if !ended {
                cx.background_executor().timer(pause).await;
            }
            let now = cx.update(|cx| {
                let state = state(cx)?;
                Some((state, view.upgrade()?.read(cx).output()))
            });
            let Some((state, output)) = now else { return };
            seen = Some(state);
            ended = state.1;
            let job = watch.clone();
            let started = Instant::now();
            let (is_ready, placed) = cx
                .background_spawn(async move {
                    let scan = matcher::scan(&job.matchers, &output.lines());
                    (scan.ready, place(scan.found, &job.folders))
                })
                .await;
            pause = PAUSE.max(started.elapsed() * 10);
            cx.update(|cx| report(&watch.label, placed, cx));
            if is_ready && let Some(ready) = ready.take() {
                ready.send(()).ok();
            }
            if ended {
                return;
            }
        }
    });
    Watching {
        _changes: changes,
        _task: task,
    }
}

fn report(label: &str, problems: Vec<(PathBuf, Found)>, cx: &mut App) {
    if let Some(servers) = LanguageServers::global(cx) {
        servers.update(cx, |s, cx| s.set_task_problems(label, problems, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_that_exist_are_listed() {
        let dir = std::env::temp_dir().join(format!("task-problems-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.c"), "").unwrap();
        std::fs::write(dir.join("sub").join("b.c"), "").unwrap();
        let text = "a.c:1:1: error: one\nb.c:2:1: error: two\nno.c:3:1: error: three\n";
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let found = matcher::scan(&matcher::for_program("gcc"), &lines).found;
        let placed = place(found, &[dir.join("sub"), dir.clone()]);
        let names: Vec<_> = placed.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(names, [dir.join("a.c"), dir.join("sub").join("b.c")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
