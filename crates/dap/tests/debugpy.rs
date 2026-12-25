//! A whole session against the real debugpy adapter: breakpoints, stopping, the
//! stack, variables, evaluation and the end of the program.
//!
//! Skipped (with a note) when no Python with debugpy is found. Set
//! `KNURL_TEST_PYTHON` to a Python that has it to run it.

use std::time::Duration;

use dap::types::*;
use dap::{Incoming, Places, adapter};
use futures::StreamExt;
use serde_json::{Map, Value, json};

fn python_with_debugpy() -> Option<String> {
    let candidates = std::env::var("KNURL_TEST_PYTHON")
        .ok()
        .into_iter()
        .chain(["python".to_string(), "python3".to_string()]);
    for python in candidates {
        let Some(path) = procs::find_program(&python) else {
            continue;
        };
        let ok = std::process::Command::new(&path)
            .args(["-c", "import debugpy"])
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

/// The next event called `name`, skipping others (with a time limit).
async fn event(incoming: &mut futures::channel::mpsc::Receiver<Incoming>, name: &str) -> Value {
    loop {
        match incoming.next().await {
            Some(Incoming::Event { event, body }) if event == name => return body,
            Some(Incoming::Closed { error }) => {
                panic!("closed while waiting for {name}: {error:?}")
            }
            None => panic!("ended while waiting for {name}"),
            _ => {}
        }
    }
}

#[test]
fn debugpy_session() {
    let Some(python) = python_with_debugpy() else {
        eprintln!("skipped: no Python with debugpy (set KNURL_TEST_PYTHON)");
        return;
    };
    let dir = std::env::temp_dir().join(format!("knurl-dap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("prog.py");
    std::fs::write(
        &script,
        "def add(a, b):\n    total = a + b\n    return total\n\nitems = [1, 2, 3]\nprint(add(2, 3))\n",
    )
    .unwrap();

    let mut body = Map::new();
    body.insert("python".into(), json!(python));
    let connection = adapter::connect("debugpy", &mut body, &dir, &Places::default()).unwrap();
    let client = connection.client.clone();
    let mut incoming = connection.incoming;
    let process = connection.process;
    let adapter_id = connection.adapter_id;
    let (script, cwd) = (script.clone(), dir.clone());

    let run = async move {
        let dir = cwd;
        let caps = client
            .request::<Initialize>(&InitializeArguments::new(&adapter_id))
            .await
            .unwrap();
        assert!(caps.supports_configuration_done_request);
        // debugpy answers `launch` only after `configurationDone`.
        let launch = client.request_raw::<Value>(
            "launch",
            json!({
                "program": script.to_string_lossy(),
                "console": "internalConsole",
                "cwd": dir.to_string_lossy(),
                "python": python,
            }),
        );
        event(&mut incoming, "initialized").await;
        let placed = client
            .request::<SetBreakpoints>(&SetBreakpointsArguments {
                source: Source {
                    path: Some(script.to_string_lossy().into_owned()),
                    ..Source::default()
                },
                breakpoints: vec![SourceBreakpoint {
                    line: 2,
                    condition: Some("a == 2".into()),
                    hit_condition: None,
                    log_message: None,
                }],
                lines: vec![2],
                source_modified: false,
            })
            .await
            .unwrap();
        assert_eq!(placed.breakpoints.len(), 1);
        client
            .request::<ConfigurationDone>(&Empty {})
            .await
            .unwrap();
        launch.await.unwrap();

        let stopped: StoppedEvent =
            serde_json::from_value(event(&mut incoming, "stopped").await).unwrap();
        assert_eq!(stopped.reason, "breakpoint");
        let thread_id = stopped.thread_id.unwrap();
        let frames = client
            .request::<StackTrace>(&StackTraceArguments {
                thread_id,
                start_frame: 0,
                levels: 20,
            })
            .await
            .unwrap();
        let top = &frames.stack_frames[0];
        assert_eq!((top.name.as_str(), top.line), ("add", 2));
        let scopes = client
            .request::<Scopes>(&FrameArguments { frame_id: top.id })
            .await
            .unwrap();
        let locals = client
            .request::<Variables>(&VariablesArguments {
                variables_reference: scopes.scopes[0].variables_reference,
            })
            .await
            .unwrap();
        let a = locals.variables.iter().find(|v| v.name == "a").unwrap();
        assert_eq!(a.value, "2");
        let sum = client
            .request::<Evaluate>(&EvaluateArguments {
                expression: "a * 10 + b".into(),
                frame_id: Some(top.id),
                context: "watch".into(),
            })
            .await
            .unwrap();
        assert_eq!(sum.result, "23");
        let bad = client
            .request::<Evaluate>(&EvaluateArguments {
                expression: "nope".into(),
                frame_id: Some(top.id),
                context: "repl".into(),
            })
            .await;
        assert!(matches!(bad, Err(dap::Error::Failed(_))), "{bad:?}");

        client
            .request::<Continue>(&ThreadArguments { thread_id })
            .await
            .unwrap();
        let mut output = String::new();
        loop {
            match incoming.next().await {
                Some(Incoming::Event { event, body }) => match event.as_str() {
                    "output" => {
                        let o: OutputEvent = serde_json::from_value(body).unwrap();
                        if o.category.as_deref() == Some("stdout") {
                            output.push_str(&o.output);
                        }
                    }
                    "terminated" => break,
                    _ => {}
                },
                other => panic!("{other:?}"),
            }
        }
        assert!(output.contains('5'), "{output:?}");
        let _ = client
            .request::<Disconnect>(&DisconnectArguments {
                restart: false,
                terminate_debuggee: true,
            })
            .await;
    };
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        futures::executor::block_on(run);
        let _ = done_tx.send(());
    });
    let finished = done_rx.recv_timeout(Duration::from_secs(60));
    if finished.is_err() {
        panic!("the debugpy session did not finish within a minute");
    }
    worker.join().unwrap();
    drop(process);
    let _ = std::fs::remove_dir_all(&dir);
}
