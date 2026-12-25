//! Sessions against an adapter of our own: it speaks the protocol on a local port the
//! way js-debug does, with a first session that only asks for the one that runs the
//! program. GPUI runs without a window.

use std::io::{BufRead, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::*;
use crate::language_servers::{AdapterAsk, ExtensionAdapter};

const LINE: usize = 4;

/// What the adapter was asked, as "session command".
type Heard = Arc<Mutex<Vec<String>>>;

fn send(stream: &TcpStream, message: Value) {
    let body = message.to_string();
    // A client that is gone is not this adapter's problem.
    let _ = write!(
        &mut &*stream,
        "Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

fn receive(reader: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim().split_once(": ") {
            Some((_, value)) => length = value.parse().ok()?,
            None => break,
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// One connection: the first session, or one it asked for (its launch says so).
fn serve(stream: TcpStream, heard: Heard, path: String) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut name = String::from("?");
    let event = |event: &str, body: Value| {
        send(
            &stream,
            json!({"seq": 1, "type": "event", "event": event, "body": body}),
        )
    };
    let mut held = None;
    while let Some(message) = receive(&mut reader) {
        if message["type"] != "request" {
            heard
                .lock()
                .unwrap()
                .push(format!("{name} answers {}", message["success"]));
            continue;
        }
        let command = message["command"].as_str().unwrap().to_owned();
        let arguments = &message["arguments"];
        if command == "launch" {
            name = arguments["name"].as_str().unwrap().to_owned();
        }
        let is_child = name.starts_with("child");
        heard.lock().unwrap().push(format!("{name} {command}"));
        let answer = |body: Value| {
            send(
                &stream,
                json!({"seq": 1, "type": "response", "request_seq": message["seq"],
                       "success": true, "command": command, "body": body}),
            )
        };
        match command.as_str() {
            "initialize" => answer(json!({
                "supportsConfigurationDoneRequest": true,
                "supportsTerminateRequest": true,
                "exceptionBreakpointFilters": [
                    {"filter": "all", "label": "Caught", "default": false}],
            })),
            "launch" => {
                // Answered only once it is configured, as many adapters do.
                held = Some(message["seq"].clone());
                event("initialized", json!({}));
            }
            "setBreakpoints" => {
                let lines = arguments["breakpoints"].as_array().unwrap();
                let placed: Vec<_> = (lines.iter())
                    .map(|_| json!({"id": 1, "verified": is_child}))
                    .collect();
                answer(json!({"breakpoints": placed}));
            }
            "configurationDone" => {
                answer(json!({}));
                send(
                    &stream,
                    json!({"seq": 1, "type": "response", "request_seq": held,
                           "success": true, "command": "launch"}),
                );
                if is_child {
                    event("stopped", json!({"reason": "breakpoint", "threadId": 1}));
                } else {
                    let child = json!({"name": format!("child of {name}"), "type": "pwa-node"});
                    let arguments = json!({"request": "launch", "configuration": child});
                    send(
                        &stream,
                        json!({"seq": 9, "type": "request", "command": "startDebugging",
                               "arguments": arguments}),
                    );
                }
            }
            "threads" => answer(json!({"threads": [{"id": 1, "name": "main"}]})),
            "stackTrace" => answer(json!({"stackFrames": [
                {"id": 7, "name": "run", "line": LINE + 1, "source": {"path": path}},
                {"id": 8, "name": "load", "line": 2, "source":
                    {"name": "<node_internals>/loader", "sourceReference": 5}},
                {"id": 9, "name": "gone", "line": 1, "source":
                    {"name": "gone", "sourceReference": 6}}]})),
            "source" if arguments["sourceReference"] == 5 => answer(json!({
                "content": "let a = 1;\nrun(a);\n", "mimeType": "text/javascript"})),
            "source" => send(
                &stream,
                json!({"seq": 1, "type": "response", "request_seq": message["seq"],
                       "success": false, "command": command, "message": "no such code"}),
            ),
            "scopes" => answer(json!({"scopes": []})),
            "continue" => {
                answer(json!({}));
                event("terminated", json!({}));
            }
            "terminate" => {
                answer(json!({}));
                event("terminated", json!({}));
            }
            "disconnect" => {
                answer(json!({}));
                break;
            }
            _ => answer(json!({})),
        }
    }
}

struct Adapter {
    port: u16,
    heard: Heard,
}

impl Adapter {
    fn start(path: &Path) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard = Heard::default();
        let (log, path) = (heard.clone(), path.to_string_lossy().into_owned());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, path) = (log.clone(), path.clone());
                std::thread::spawn(move || serve(stream, log, path));
            }
        });
        Self { port, heard }
    }

    fn request(&self, name: &str, group: Option<u64>) -> StartRequest {
        let body = json!({"name": name, "debugServer": self.port});
        StartRequest {
            config: LaunchConfig {
                name: name.into(),
                kind: "node".into(),
                request: "launch".into(),
                body: body.as_object().unwrap().clone(),
            },
            vars: LaunchVariables {
                workspace_folder: std::env::temp_dir(),
                ..LaunchVariables::default()
            },
            no_debug: false,
            group,
            extension: None,
            resolved: None,
        }
    }

    fn was_asked(&self, what: &str) -> bool {
        self.heard.lock().unwrap().iter().any(|h| h == what)
    }
}

struct Run {
    debugger: Entity<Debugger>,
    ended: Arc<Mutex<Vec<(u64, bool)>>>,
    /// Messages, and the lines of code without a file that was to be shown.
    said: Arc<Mutex<Vec<String>>>,
}

impl Run {
    /// Waits until `done`; fails with `what` after a while.
    async fn until(&self, what: &str, cx: &mut AsyncApp, done: impl Fn(&Debugger) -> bool) {
        let started = Instant::now();
        while !self.debugger.read_with(cx, |d, _| done(d)) {
            if started.elapsed() > Duration::from_secs(10) {
                let console = self.debugger.read_with(cx, |d, _| d.console.text());
                panic!("waited for: {what}\n{console}");
            }
            cx.background_executor()
                .timer(Duration::from_millis(5))
                .await;
        }
    }

    fn update<R>(
        &self,
        cx: &mut AsyncApp,
        change: impl FnOnce(&mut Debugger, &mut Context<Debugger>) -> R,
    ) -> R {
        self.debugger.update(cx, change)
    }
}

fn focus(d: &Debugger) -> String {
    let paused = d.state() == Some(SessionState::Stopped) && d.execution.is_some();
    let name = d.session().map_or("nothing", |s| s.name.as_ref());
    format!("{name}{}", if paused { ", paused" } else { "" })
}

async fn sessions_run_side_by_side(run: &Run, adapter: &Adapter, path: &Path, cx: &mut AsyncApp) {
    // The first session stays behind the one it asked for.
    let one = run.update(cx, |d, cx| d.start(adapter.request("one", None), cx));
    let one = one.unwrap();
    run.until("the child of one to pause", cx, |d| {
        focus(d) == "child of one, paused"
    })
    .await;
    run.update(cx, |d, _| {
        let shown: Vec<_> = d.shown_sessions().map(|s| s.name.to_string()).collect();
        assert_eq!(shown, ["child of one"]);
        // The first session could not place it, the one with the program could.
        assert_eq!(d.file_breakpoints(path)[0].verified, Some(true));
        assert!(d.is_running("one") && !d.is_running("two"));
    });
    assert!(adapter.was_asked("one answers true"));

    // Another that pauses meanwhile does not take the focus.
    let two = run.update(cx, |d, cx| d.start(adapter.request("two", None), cx));
    let two = two.unwrap();
    run.until("the child of two to pause", cx, |d| {
        (d.shown_sessions()).any(|s| s.name == "child of two" && !s.frames.is_empty())
    })
    .await;
    run.update(cx, |d, cx| {
        assert_eq!(focus(d), "child of one, paused");
        // Going on with the first leaves the second to look at.
        d.command(StepCommand::Continue, cx);
        assert_eq!(focus(d), "child of two, paused");
    });

    // Its program ends; its family stays until it is stopped, on its own.
    run.until("the child of one to end", cx, |d| {
        !d.sessions.iter().any(|s| s.name == "child of one")
    })
    .await;
    assert!(run.ended.lock().unwrap().is_empty());
    let first = run.update(cx, |d, _| d.by_id(one).map(|s| s.id));
    run.update(cx, |d, cx| d.focus_session(first.unwrap(), cx));
    run.update(cx, |d, cx| d.stop(cx));
    run.until("one to end", cx, |d| d.by_id(one).is_none())
        .await;
    assert_eq!(*run.ended.lock().unwrap(), [(one, false)]);

    // Restarting tells the window to start it again.
    run.update(cx, |d, cx| {
        assert_eq!(focus(d), "child of two, paused");
        d.restart(cx);
    });
    run.until("two to end", cx, |d| !d.is_debugging()).await;
    assert_eq!(*run.ended.lock().unwrap(), [(one, false), (two, true)]);
    assert!(adapter.was_asked("child of two disconnect"));
    run.update(cx, |d, _| {
        assert_eq!(d.file_breakpoints(path)[0].verified, None);
        assert!(d.execution.is_none() && d.focus.is_none());
    });
}

async fn code_without_a_file_is_shown(run: &Run, adapter: &Adapter, cx: &mut AsyncApp) {
    let asked = || {
        let heard = adapter.heard.lock().unwrap();
        heard
            .iter()
            .filter(|h| *h == "child of code source")
            .count()
    };
    let code = |d: &Debugger| match &d.execution {
        Some((Place::Source(buffer), at)) => Some((buffer.clone(), *at)),
        _ => None,
    };
    run.said.lock().unwrap().clear();
    run.update(cx, |d, cx| d.start(adapter.request("code", None), cx))
        .unwrap();
    run.until("the child of code to pause", cx, |d| {
        focus(d) == "child of code, paused"
    })
    .await;
    let id = run.update(cx, |d, cx| {
        let id = d.session().unwrap().id;
        d.select_frame(id, 1, cx);
        assert!(d.execution.is_none());
        id
    });
    run.until("the code", cx, |d| code(d).is_some()).await;
    let (buffer, at) = run.debugger.read_with(cx, |d, _| code(d)).unwrap();
    assert_eq!((at.line, at.top), (1, false));
    buffer.read_with(cx, |b, _| {
        assert_eq!(b.doc().rope, "let a = 1;\nrun(a);\n");
        assert_eq!(b.doc().file_name(), "loader.js");
        assert!(b.why_read_only().unwrap().contains("no file"));
        assert_eq!(b.execution(), Some(at));
    });

    // Chosen again it is the same document, without asking; the file in between takes
    // the mark away.
    run.update(cx, |d, cx| {
        d.select_frame(id, 0, cx);
        assert_eq!(buffer.read(cx).execution(), None);
        d.select_frame(id, 1, cx);
        assert_eq!(code(d).unwrap().0, buffer);
        // Code the adapter does not have.
        d.select_frame(id, 2, cx);
    });
    assert_eq!(asked(), 1);
    run.until("the refusal", cx, |_| {
        let said = run.said.lock().unwrap();
        said.iter().any(|s| s.contains("no such code"))
    })
    .await;
    run.update(cx, |d, cx| {
        assert!(d.execution.is_none());
        assert_eq!(buffer.read(cx).execution(), None);
        d.stop(cx);
    });
    run.until("code to end", cx, |d| !d.is_debugging()).await;
    let said = run.said.lock().unwrap();
    assert_eq!(said.iter().filter(|s| *s == "source 1").count(), 2);
}

async fn a_group_stops_together(run: &Run, adapter: &Adapter, cx: &mut AsyncApp) {
    run.ended.lock().unwrap().clear();
    let ids = run.update(cx, |d, cx| {
        let group = Some(d.new_group());
        ["a", "b"].map(|name| d.start(adapter.request(name, group), cx).unwrap())
    });
    run.until("both to pause", cx, |d| {
        let paused = |s: &&Session| s.state == SessionState::Stopped;
        d.shown_sessions().filter(paused).count() == 2
    })
    .await;
    run.update(cx, |d, cx| {
        // The same exceptions for the whole family.
        d.toggle_exception_filter(0, cx);
        let on = |s: &Session| s.exceptions_on() == ["all"];
        let family = d.session().unwrap().family;
        assert!(d.sessions.iter().all(|s| on(s) == (s.family == family)));
        d.stop(cx);
    });
    run.until("both to end", cx, |d| !d.is_debugging()).await;
    let mut ended = run.ended.lock().unwrap().clone();
    ended.sort_unstable();
    assert_eq!(ended, ids.map(|id| (id, false)));

    // Stopped before its adapter is even connected.
    run.ended.lock().unwrap().clear();
    let id = run.update(cx, |d, cx| {
        let id = d.start(adapter.request("early", None), cx);
        assert_eq!(d.state(), Some(SessionState::Starting));
        d.stop(cx);
        assert!(!d.is_debugging());
        id.unwrap()
    });
    run.until("early to be told", cx, |_| {
        !run.ended.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(*run.ended.lock().unwrap(), [(id, false)]);
}

/// What the stand-in for the hosts was asked, as "session's name: extension kind".
type Asked = Arc<Mutex<Vec<String>>>;

/// An adapter as an extension gives it: the stand-in adapter on its port, or the same
/// behind a relay, as an adapter that runs in a host is reached.
fn give_adapter(port: u16, ask: AdapterAsk, asked: &Asked) -> Result<ExtensionAdapter, String> {
    let name = ask.configuration["name"].as_str().unwrap_or("?").to_owned();
    asked
        .lock()
        .unwrap()
        .push(format!("{name}: {} {}", ask.extension, ask.kind));
    if name.contains("refused") {
        return Err("Mock needs full access to start its debugger".into());
    }
    if !name.contains("inline") {
        return Ok(ExtensionAdapter::Server {
            host: Some("localhost".into()),
            port,
        });
    }
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|e| e.to_string())?;
    let out = stream.try_clone().map_err(|e| e.to_string())?;
    let (connection, relay) = dap::relay::relay("mock", "mock", move |message| {
        send(&out, message);
        true
    })?;
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        while let Some(message) = receive(&mut reader) {
            if !relay.feed(&message) {
                break;
            }
        }
    });
    Ok(ExtensionAdapter::Connected(connection))
}

fn extension_request(adapter: &Adapter, name: &str) -> StartRequest {
    let mut request = adapter.request(name, None);
    request.config.kind = "mock".into();
    let body = json!({"name": name, "type": "mock", "request": "launch"});
    request.resolved = Some(body.as_object().unwrap().clone());
    request.extension = Some(ExtensionDebugger {
        extension: "test.mock".into(),
        name: "Mock".into(),
        access: extensions::Access::Full,
    });
    request
}

async fn adapters_of_extensions(run: &Run, adapter: &Adapter, cx: &mut AsyncApp) {
    let asked = Asked::default();
    let (port, log) = (adapter.port, asked.clone());
    run.update(cx, |d, _| {
        d.stand_in = Some(std::rc::Rc::new(move |ask| give_adapter(port, ask, &log)));
    });
    for name in ["served", "inline"] {
        run.ended.lock().unwrap().clear();
        let id = run.update(cx, |d, cx| d.start(extension_request(adapter, name), cx));
        let id = id.unwrap();
        let child = format!("child of {name}");
        run.until("the child to pause", cx, |d| {
            focus(d) == format!("{child}, paused")
        })
        .await;
        // The extension's factory gives each of its sessions an adapter, the one an
        // adapter asked for too; the configuration goes as it was given.
        assert_eq!(
            asked.lock().unwrap().split_off(0),
            [
                format!("{name}: test.mock mock"),
                format!("{child}: test.mock mock")
            ]
        );
        assert!(adapter.was_asked(&format!("{name} launch")));
        // An extension's own request, and its answer.
        let child_id = run.update(cx, |d, _| d.session().unwrap().id);
        let answer = run.update(cx, |d, cx| {
            d.custom_request(child_id, "evaluate", json!({"expression": "1"}), cx)
        });
        assert_eq!(answer.await, Ok(json!({})));
        assert!(adapter.was_asked(&format!("{child} evaluate")));
        let refused = run.update(cx, |d, cx| d.custom_request(child_id, "", Value::Null, cx));
        assert!(refused.await.is_err());
        run.update(cx, |d, cx| d.stop_session(child_id, cx));
        run.until("its family to end", cx, |d| !d.is_debugging())
            .await;
        assert_eq!(*run.ended.lock().unwrap(), [(id, false)]);
    }

    // An adapter that can't be given ends the session, saying why.
    run.said.lock().unwrap().clear();
    let id = run.update(cx, |d, cx| {
        d.start(extension_request(adapter, "refused"), cx)
    });
    run.until("refused to end", cx, |d| !d.is_debugging()).await;
    assert_eq!(
        run.ended.lock().unwrap().last(),
        Some(&(id.unwrap(), false))
    );
    let said = run.said.lock().unwrap();
    assert!(
        said.iter().any(|s| s.contains("needs full access")),
        "{said:?}"
    );
    drop(said);
    run.update(cx, |d, _| d.stand_in = None);
}

// macOS lets only a program's main thread run an application, and tests are not on it.
#[cfg(not(target_os = "macos"))]
#[test]
fn sessions() {
    let path = std::env::temp_dir().join("knurl-sessions-test.js");
    let adapter = Adapter::start(&path);
    let finished = Arc::new(Mutex::new(false));
    let done = finished.clone();
    gpui_platform::headless().run(move |cx| {
        // Not `init`: that reads (and later writes) the user's own breakpoints.
        let debugger = cx.new(|_| Debugger::empty());
        let ended = Arc::<Mutex<Vec<(u64, bool)>>>::default();
        let log = ended.clone();
        let said = Arc::<Mutex<Vec<String>>>::default();
        let words = said.clone();
        cx.subscribe(&debugger, move |_, event, _| match event {
            DebuggerEvent::SessionEnded { id, restart } => {
                log.lock().unwrap().push((*id, *restart))
            }
            DebuggerEvent::Message(text) => words.lock().unwrap().push(text.clone()),
            DebuggerEvent::ShowSource { line, .. } => {
                words.lock().unwrap().push(format!("source {line}"))
            }
            _ => {}
        })
        .detach();
        debugger.update(cx, |d, cx| {
            d.set_file_breakpoints(&path, vec![Breakpoint::new(LINE)], cx)
        });
        let run = Run {
            debugger,
            ended,
            said,
        };
        cx.spawn(async move |cx| {
            sessions_run_side_by_side(&run, &adapter, &path, cx).await;
            a_group_stops_together(&run, &adapter, cx).await;
            code_without_a_file_is_shown(&run, &adapter, cx).await;
            adapters_of_extensions(&run, &adapter, cx).await;
            *done.lock().unwrap() = true;
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    assert!(*finished.lock().unwrap());
}
