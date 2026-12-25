//! Looking into a paused program: its stack, variables and watch expressions, and what
//! the Debug Console evaluates.

use super::*;

impl Debugger {
    /// Session `id` stopped: reads its threads and stack, and shows it unless the user
    /// is looking at another that is paused.
    pub(super) fn stopped(&mut self, id: u64, stopped: StoppedEvent, cx: &mut Context<Self>) {
        let busy = (self.session()).is_some_and(|s| s.state == SessionState::Stopped);
        let Some(session) = self.by_id_mut(id) else {
            return;
        };
        session.state = SessionState::Stopped;
        session.stop_reason = Some(
            stopped
                .description
                .clone()
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| stop_reason_text(&stopped.reason))
                .into(),
        );
        let client = session.client.clone();
        let wanted = stopped.thread_id.or(session.stopped_thread);
        session.stack_task = Some(cx.spawn(async move |this, cx| {
            let threads = cx
                .background_spawn(client.request::<Threads>(&Empty {}))
                .await
                .map(|t| t.threads)
                .unwrap_or_default();
            let Some(thread) = wanted.or_else(|| threads.first().map(|t| t.id)) else {
                return;
            };
            let frames = cx
                .background_spawn(client.request::<StackTrace>(&StackTraceArguments {
                    thread_id: thread,
                    start_frame: 0,
                    levels: MAX_FRAMES,
                }))
                .await;
            this.update(cx, |this, cx| {
                let focused = this.focus == Some(id);
                let Some(s) = this.by_id_mut(id) else {
                    return;
                };
                let mut threads = threads;
                threads.truncate(MAX_THREADS);
                s.threads = threads;
                s.stopped_thread = Some(thread);
                match frames {
                    Ok(frames) => {
                        let mut frames = frames.stack_frames;
                        frames.truncate(MAX_FRAMES as usize);
                        let first = first_shown(&frames);
                        s.frames = frames;
                        s.selected_frame = first;
                        if focused {
                            this.select_frame(id, first, cx);
                        }
                        this.changed(cx);
                    }
                    Err(err) => {
                        this.console.push_line(
                            &format!("Could not read the call stack: {err}"),
                            ConsoleKind::Error,
                        );
                        this.changed(cx);
                    }
                }
            })
            .ok();
        }));
        if let Some(text) = stopped.text.filter(|t| !t.is_empty()) {
            self.console.push_line(&text, ConsoleKind::Error);
        }
        if !busy {
            self.focus = Some(id);
        }
        self.changed(cx);
    }

    /// Session `id` runs again: what was shown for the stop goes.
    pub(super) fn running(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(s) = self.by_id_mut(id) {
            s.state = SessionState::Running;
            s.stop_reason = None;
            s.frames.clear();
            s.scopes.clear();
            s.children.clear();
            s.watch_values.clear();
            s.stack_task = None;
            s.source_task = None;
        }
        if self.focus == Some(id) {
            self.set_execution(None, cx);
        }
        self.changed(cx);
    }

    /// Shows frame `index` of session `id`'s stopped thread: its line, scopes and
    /// watches. The session gets the focus.
    pub fn select_frame(&mut self, id: u64, index: usize, cx: &mut Context<Self>) {
        let watches: Vec<String> = self.watches.iter().map(|w| w.to_string()).collect();
        let Some(s) = self.by_id_mut(id) else {
            return;
        };
        let Some(frame) = s.frames.get(index).cloned() else {
            return;
        };
        s.selected_frame = index;
        s.scopes.clear();
        s.children.clear();
        s.watch_values = vec![WatchValue::Pending; watches.len()];
        let client = s.client.clone();
        s.source_task = None;
        self.focus = Some(id);
        let line = (frame.line as usize).saturating_sub(1);
        let at = ExecutionLine {
            line,
            top: index == 0,
        };
        match frame_code(&frame) {
            Some(FrameCode::File(path)) => {
                self.set_execution(Some((Place::File(path.clone()), at)), cx);
                cx.emit(DebuggerEvent::ShowLocation { path, line });
            }
            Some(FrameCode::Source(reference)) => {
                self.set_execution(None, cx);
                self.show_source(id, &frame, reference, at, cx);
            }
            None => {
                self.set_execution(None, cx);
                cx.emit(DebuggerEvent::Message(format!(
                    "The source of “{}” is not available.",
                    frame.name
                )));
            }
        }
        let task = cx.spawn(async move |this, cx| {
            let scopes = cx
                .background_spawn(client.request::<Scopes>(&FrameArguments { frame_id: frame.id }))
                .await;
            this.update(cx, |this, cx| {
                let Some(s) = this.by_id_mut(id) else {
                    return;
                };
                if let Ok(scopes) = scopes {
                    s.scopes = scopes.scopes;
                    // The first cheap scope (locals) opens by itself the first time.
                    let scopes = s.scopes.clone();
                    if let Some(first) = scopes.iter().find(|sc| !sc.expensive)
                        && !this.expanded.iter().any(|k| !k.starts_with("watch\u{1f}"))
                    {
                        this.expanded.insert(scope_key(first));
                    }
                    for scope in &scopes {
                        let key = scope_key(scope);
                        if this.expanded.contains(&key) {
                            this.load_children(id, scope.variables_reference, key, 0, cx);
                        }
                    }
                }
                this.changed(cx);
            })
            .ok();
            for (i, expression) in watches.into_iter().enumerate() {
                let value = cx
                    .background_spawn(client.request::<Evaluate>(&EvaluateArguments {
                        expression,
                        frame_id: Some(frame.id),
                        context: "watch".into(),
                    }))
                    .await;
                this.update(cx, |this, cx| {
                    let Some(s) = this.by_id_mut(id) else {
                        return;
                    };
                    let value = match value {
                        Ok(v) => WatchValue::Value(cut(&v.result).into(), v.variables_reference),
                        Err(e) => WatchValue::Error(cut(&e.to_string()).into()),
                    };
                    if let Some(slot) = s.watch_values.get_mut(i) {
                        *slot = value;
                    }
                    let key = watch_key(i);
                    let children = match s.watch_values.get(i) {
                        Some(WatchValue::Value(_, reference)) => *reference,
                        _ => 0,
                    };
                    if children > 0 && this.expanded.contains(&key) {
                        let reference = children;
                        this.load_children(id, reference, key, 0, cx);
                    }
                    this.changed(cx);
                })
                .ok();
            }
        });
        if let Some(s) = self.by_id_mut(id) {
            s.stack_task = Some(task);
        }
        self.changed(cx);
    }

    /// Fetches the children of `reference` (shown under `key`), then those of children
    /// that were expanded before.
    fn load_children(
        &mut self,
        id: u64,
        reference: i64,
        key: String,
        depth: usize,
        cx: &mut Context<Self>,
    ) {
        if reference <= 0 || depth > MAX_EXPAND_DEPTH {
            return;
        }
        let Some(s) = self.by_id_mut(id) else {
            return;
        };
        if matches!(
            s.children.get(&reference),
            Some(Children::Loaded(..) | Children::Loading)
        ) {
            return;
        }
        s.children.insert(reference, Children::Loading);
        let client = s.client.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    client
                        .request::<Variables>(&VariablesArguments {
                            variables_reference: reference,
                        })
                        .await
                        .map(|v| {
                            let more = v.variables.len() > MAX_CHILDREN;
                            let mut list = v.variables;
                            list.truncate(MAX_CHILDREN);
                            for var in &mut list {
                                var.value = cut(&var.value);
                            }
                            (list, more)
                        })
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(s) = this.sessions.iter_mut().find(|s| s.id == id) else {
                    return;
                };
                match result {
                    Ok((list, more)) => {
                        let again: Vec<(i64, String)> = list
                            .iter()
                            .filter(|v| v.variables_reference > 0)
                            .map(|v| (v.variables_reference, child_key(&key, &v.name)))
                            .filter(|(_, k)| this.expanded.contains(k))
                            .collect();
                        s.children.insert(reference, Children::Loaded(list, more));
                        for (reference, key) in again {
                            this.load_children(id, reference, key, depth + 1, cx);
                        }
                    }
                    Err(err) => {
                        s.children
                            .insert(reference, Children::Failed(err.to_string().into()));
                    }
                }
                this.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Opens or closes a scope, variable or watch result in the Variables or Watch
    /// list.
    pub fn toggle_expanded(&mut self, key: String, reference: i64, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key.clone());
            if let Some(id) = self.focus {
                self.load_children(id, reference, key, 0, cx);
            }
        }
        self.changed(cx);
    }

    pub fn is_expanded(&self, key: &str) -> bool {
        self.expanded.contains(key)
    }

    /// Shows the line of a frame whose code has no file, asking the adapter for the
    /// text unless it is open already.
    fn show_source(
        &mut self,
        id: u64,
        frame: &StackFrame,
        reference: i64,
        at: ExecutionLine,
        cx: &mut Context<Self>,
    ) {
        let (Some(s), Some(source)) = (self.by_id_mut(id), frame.source.clone()) else {
            return;
        };
        if let Some(buffer) = s.sources.get(&reference).and_then(WeakEntity::upgrade) {
            return self.show_in(buffer, at, cx);
        }
        let name = frame_file_name(frame);
        let request = s.client.request::<SourceRequest>(&SourceArguments {
            source,
            source_reference: reference,
        });
        // Dropped when another frame is chosen or the program goes on.
        s.source_task = Some(cx.spawn(async move |this, cx| {
            let text = cx.background_spawn(async move {
                let answer = request.await.map_err(|e| e.to_string())?;
                if answer.content.len() > MAX_SOURCE_BYTES {
                    return Err("it is too large to show".into());
                }
                // Only its name can say what language it is; js-debug's have none.
                let is_js = (answer.mime_type).is_some_and(|m| m.contains("javascript"));
                let known = Path::new(&name).extension().is_some();
                let name = if is_js && !known {
                    format!("{name}.js")
                } else {
                    name
                };
                Ok::<_, String>((text::Rope::from_str(&answer.content), name))
            });
            let text = text.await;
            this.update(cx, |this, cx| {
                let (text, name) = match text {
                    Ok(text) => text,
                    Err(err) => {
                        let err = format!("The code could not be shown: {err}.");
                        return cx.emit(DebuggerEvent::Message(err));
                    }
                };
                let why = "This code has no file: it can't be edited.";
                let buffer = cx.new(|_| Buffer::read_only_because(why, text, Path::new(&name)));
                let Some(s) = this.by_id_mut(id) else {
                    return;
                };
                s.sources.retain(|_, b| b.upgrade().is_some());
                s.sources.insert(reference, buffer.downgrade());
                if this.focus == Some(id) {
                    this.show_in(buffer, at, cx);
                }
            })
            .ok();
        }));
    }

    fn show_in(&mut self, source: Entity<Buffer>, at: ExecutionLine, cx: &mut Context<Self>) {
        self.set_execution(Some((Place::Source(source.clone()), at)), cx);
        let line = at.line;
        cx.emit(DebuggerEvent::ShowSource { source, line });
        self.changed(cx);
    }

    pub(super) fn set_execution(
        &mut self,
        execution: Option<(Place, ExecutionLine)>,
        cx: &mut Context<Self>,
    ) {
        let old = std::mem::replace(&mut self.execution, execution.clone());
        if let Some((path, _)) = old
            && execution.as_ref().is_none_or(|(p, _)| *p != path)
            && let Some(buffer) = self.buffer_for(&path)
        {
            buffer.update(cx, |b, cx| b.set_execution(None, cx));
        }
        if let Some((path, line)) = execution
            && let Some(buffer) = self.buffer_for(&path)
        {
            buffer.update(cx, |b, cx| b.set_execution(Some(line), cx));
        }
    }

    fn buffer_for(&self, place: &Place) -> Option<Entity<Buffer>> {
        match place {
            Place::File(path) => self.files.get(path)?.buffer.as_ref()?.upgrade(),
            Place::Source(buffer) => Some(buffer.clone()),
        }
    }

    // ---------------------------------------------------------------- watch and console

    pub fn add_watch(&mut self, expression: String, cx: &mut Context<Self>) {
        let expression = expression.trim();
        if expression.is_empty() || self.watches.len() >= MAX_WATCHES {
            return;
        }
        self.watches.push(cut(expression).into());
        self.refresh_watches(cx);
    }

    pub fn remove_watch(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.watches.len() {
            self.watches.remove(index);
            // Expanded watch results are keyed by position: forget them.
            self.expanded.retain(|k| !k.starts_with("watch\u{1f}"));
            self.refresh_watches(cx);
        }
    }

    fn refresh_watches(&mut self, cx: &mut Context<Self>) {
        // The other sessions evaluate them when they get the focus.
        let stopped = (self.session()).filter(|s| s.state == SessionState::Stopped);
        if let Some((id, frame)) = stopped.map(|s| (s.id, s.selected_frame)) {
            self.select_frame(id, frame, cx);
        }
        self.changed(cx);
    }

    /// Evaluates an expression typed into the Debug Console, in the chosen frame.
    pub fn evaluate(&mut self, expression: String, cx: &mut Context<Self>) {
        let expression = expression.trim().to_string();
        if expression.is_empty() {
            return;
        }
        self.console
            .push_line(&format!("> {expression}"), ConsoleKind::Input);
        let Some(s) = self.session() else {
            self.console
                .push_line("No debug session is running.", ConsoleKind::Error);
            return self.changed(cx);
        };
        let frame_id = s.frames.get(s.selected_frame).map(|f| f.id);
        let request = s.client.request::<Evaluate>(&EvaluateArguments {
            expression,
            frame_id,
            context: "repl".into(),
        });
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(request).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(r) => this.console.push_line(&r.result, ConsoleKind::Result),
                    Err(e) => this.console.push_line(&e.to_string(), ConsoleKind::Error),
                }
                this.changed(cx);
            })
            .ok();
        })
        .detach();
        self.changed(cx);
    }
}
