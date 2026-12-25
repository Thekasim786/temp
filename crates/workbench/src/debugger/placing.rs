//! Breakpoints in the running sessions: each session is told a file's breakpoints a
//! moment after they change, and says which it could place. One that any session placed
//! is shown as placed: another may simply not run that code.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct SentBreakpoint {
    line: usize,
    condition: Option<String>,
    hit_condition: Option<String>,
    log_message: Option<String>,
}

/// One file's breakpoints as a session knows them.
#[derive(Debug, Default)]
pub(super) struct Placed {
    sent: Vec<SentBreakpoint>,
    /// The adapter's id for each and whether it is placed; empty until it answers.
    answers: Vec<(Option<i64>, bool)>,
}

impl Placed {
    /// Whether the breakpoint on `line` is placed, if the session said.
    fn verified(&self, line: usize) -> Option<bool> {
        let at = self.sent.iter().position(|s| s.line == line)?;
        self.answers.get(at).map(|(_, verified)| *verified)
    }
}

/// What to show for a breakpoint, from what each session says of it.
fn verdict(answers: impl Iterator<Item = bool>) -> Option<bool> {
    answers.reduce(|a, b| a || b)
}

impl Debugger {
    /// Tells the sessions about `path` a moment from now.
    pub(super) fn schedule_send(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.sessions.is_empty() {
            return;
        }
        let Some(entry) = self.files.get_mut(&path) else {
            return;
        };
        entry.send_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEND_DELAY).await;
            let sends = this
                .update(cx, |this, cx| {
                    let sessions: Vec<u64> = this.sessions.iter().map(|s| s.id).collect();
                    (sessions.into_iter())
                        .filter_map(|id| this.send_breakpoints(id, &path, cx))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for send in sends {
                send.await;
            }
        }));
    }

    /// Session `id` takes breakpoints from now on: sends it those of its folder and of
    /// open files, never every file that ever had one.
    pub(super) fn send_all_breakpoints(
        &mut self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> Vec<Task<()>> {
        let Some(s) = self.by_id_mut(id) else {
            return Vec::new();
        };
        s.takes_breakpoints = true;
        let folder = s.request.vars.workspace_folder.clone();
        let paths: Vec<PathBuf> = (self.files.iter())
            .filter(|(p, e)| {
                e.breakpoints.iter().any(|b| b.enabled) && in_scope(p, e, Some(&folder))
            })
            .map(|(p, _)| p.clone())
            .collect();
        (paths.iter())
            .filter_map(|path| self.send_breakpoints(id, path, cx))
            .collect()
    }

    /// Sends a file's enabled breakpoints to session `id` if they changed since last
    /// sent; the task finishes once the answer is applied.
    fn send_breakpoints(
        &mut self,
        id: u64,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        let entry = self.files.get(path)?;
        let wanted: Vec<SentBreakpoint> = (entry.breakpoints.iter())
            .filter(|b| b.enabled)
            .map(|b| SentBreakpoint {
                line: b.line,
                condition: b.condition.clone(),
                hit_condition: b.hit_condition.clone(),
                log_message: b.log_message.clone(),
            })
            .collect();
        let buffer = entry.buffer.as_ref().and_then(WeakEntity::upgrade);
        let dirty = buffer.is_some_and(|b| b.read(cx).doc().dirty);
        let s = self.by_id_mut(id)?;
        if s.no_debug || !s.takes_breakpoints {
            return None;
        }
        let same = match s.placed.get(path) {
            Some(placed) => placed.sent == wanted,
            None => wanted.is_empty(),
        };
        if same {
            return None;
        }
        let args = SetBreakpointsArguments {
            source: Source {
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()),
                path: Some(path.to_string_lossy().into_owned()),
                ..Source::default()
            },
            breakpoints: wanted
                .iter()
                .map(|b| SourceBreakpoint {
                    line: (b.line + 1) as u32,
                    condition: b.condition.clone(),
                    hit_condition: b.hit_condition.clone(),
                    log_message: b.log_message.clone(),
                })
                .collect(),
            lines: wanted.iter().map(|b| (b.line + 1) as u32).collect(),
            source_modified: dirty,
        };
        let placed = Placed {
            sent: wanted.clone(),
            answers: Vec::new(),
        };
        s.placed.insert(path.to_path_buf(), placed);
        let request = s.client.request::<SetBreakpoints>(&args);
        let path = path.to_path_buf();
        Some(cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(request).await;
            this.update(cx, |this, cx| {
                let Some(s) = this.by_id_mut(id) else {
                    return;
                };
                // If they changed again meanwhile, the newer answer will come.
                let Some(placed) = s.placed.get_mut(&path).filter(|p| p.sent == wanted) else {
                    return;
                };
                let answers = result.as_ref().map(|r| r.breakpoints.as_slice());
                let answers = answers.unwrap_or_default();
                placed.answers = (0..wanted.len())
                    .map(|i| answers.get(i).map_or((None, false), |b| (b.id, b.verified)))
                    .collect();
                if let Err(err) = result {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    this.console.push_line(
                        &format!("Breakpoints in {name} could not be set: {err}"),
                        ConsoleKind::Error,
                    );
                }
                this.show_verified(&path, cx);
            })
            .ok();
        }))
    }

    /// Session `id` changed its mind about one of its breakpoints.
    pub(super) fn mark_verified(
        &mut self,
        id: u64,
        bp_id: i64,
        verified: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.by_id_mut(id) else {
            return;
        };
        let found = s.placed.iter_mut().find_map(|(path, placed)| {
            let mut answers = placed.answers.iter_mut();
            let answer = answers.find(|(id, _)| *id == Some(bp_id))?;
            answer.1 = verified;
            Some(path.clone())
        });
        if let Some(path) = found {
            self.show_verified(&path, cx);
        }
    }

    /// Marks a file's breakpoints as the sessions see them now.
    pub(super) fn show_verified(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(entry) = self.files.get(path) else {
            return;
        };
        let mut list = entry.breakpoints.clone();
        for b in &mut list {
            let placed = self.sessions.iter().filter_map(|s| s.placed.get(path));
            b.verified = (b.enabled)
                .then(|| verdict(placed.filter_map(|p| p.verified(b.line))))
                .flatten();
        }
        if list == entry.breakpoints {
            return;
        }
        match entry.buffer.as_ref().and_then(WeakEntity::upgrade) {
            Some(buffer) => buffer.update(cx, |b, cx| b.set_breakpoints(list, cx)),
            None => {
                if let Some(entry) = self.files.get_mut(path) {
                    entry.breakpoints = list;
                }
                self.changed(cx);
            }
        }
    }

    /// Turns an exception filter (Raised / Uncaught Exceptions) of the focused session
    /// on or off, in its whole family.
    pub fn toggle_exception_filter(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(s) = self.session() else {
            return;
        };
        let Some((filter, on)) = s.exception_filters.get(index) else {
            return;
        };
        let (family, filter, on) = (s.family, filter.filter.clone(), !on);
        for s in self.sessions.iter_mut().filter(|s| s.family == family) {
            let mut filters = s.exception_filters.iter_mut();
            let Some(theirs) = filters.find(|(f, _)| f.filter == filter) else {
                continue;
            };
            theirs.1 = on;
            // One that is still starting is told when it takes breakpoints.
            if s.takes_breakpoints {
                let filters = s.exceptions_on();
                let request = s.client.request::<SetExceptionBreakpoints>(
                    &SetExceptionBreakpointsArguments { filters },
                );
                cx.background_spawn(async move { drop(request.await) })
                    .detach();
            }
        }
        self.changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_breakpoint_placed_in_one_session_is_placed() {
        let sent = |line| SentBreakpoint {
            line,
            condition: None,
            hit_condition: None,
            log_message: None,
        };
        let mut placed = Placed {
            sent: vec![sent(3), sent(8)],
            answers: Vec::new(),
        };
        // Nothing is said before the adapter answers.
        assert_eq!(placed.verified(3), None);
        placed.answers = vec![(Some(1), false), (None, true)];
        assert_eq!(placed.verified(3), Some(false));
        assert_eq!(placed.verified(8), Some(true));
        assert_eq!(placed.verified(4), None);
        assert_eq!(verdict([].into_iter()), None);
        assert_eq!(verdict([false, true, false].into_iter()), Some(true));
        assert_eq!(verdict([false, false].into_iter()), Some(false));
    }
}
