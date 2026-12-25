//! The real helper program, started and kept by `plugins::call` as the editor does it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use plugins::{Answer, Call, Input, Output, Reply, Request};

#[path = "../src/run/tests/made.rs"]
mod made;

const HELPER: &str = env!("CARGO_BIN_EXE_knurl-plugin");

fn call(code: &Path, text: &str, cancel: &AtomicBool) -> Result<Reply, String> {
    let request = Request {
        root: None,
        call: Call::Command {
            command: "go".into(),
            input: Input {
                text: text.into(),
                ..Input::default()
            },
        },
    };
    plugins::call(Path::new(HELPER), code, &request, cancel)
}

fn file(name: &str, code: &[u8]) -> PathBuf {
    let name = format!("knurl-helper-{name}-{}.wasm", std::process::id());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, code).unwrap();
    path
}

const NOTHING: &str = "(i32.const 16)";
/// Answers with the error `a.txt`.
const FAILS: &str = "(call $fail (i32.const 1024) (i32.const 5))";

/// One test: helpers are shared by the whole program, and `forget` ends all.
#[test]
fn helpers_are_kept_replaced_and_ended() {
    let go = AtomicBool::new(false);
    let nothing = Ok(Answer::Command(Output::default()));
    let code = file("one", &made::plugin("", NOTHING));
    // More than a pipe holds, there and back.
    let large = "é\n".repeat(300_000);
    for text in ["", "a", &large, ""] {
        assert_eq!(call(&code, text, &go).unwrap().result, nothing);
    }

    // Kept: it still runs the code it has compiled, until the plugins change.
    std::fs::write(&code, made::plugin("", FAILS)).unwrap();
    assert_eq!(call(&code, "", &go).unwrap().result, nothing);
    plugins::forget();
    let changed = call(&code, "", &go).unwrap();
    assert_eq!(changed.result, Err("a.txt".into()));

    // Two at once.
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                for _ in 0..5 {
                    let reply = call(&code, "", &go).unwrap();
                    assert_eq!(reply.result, Err("a.txt".into()));
                }
            });
        }
    });

    // Not wanted any more: ends at once, and the next call works.
    let endless = file("endless", &made::plugin("", "(loop (br 0)) unreachable"));
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = call(&endless, "", &stop).unwrap_err();
        assert!(err.contains("stopped"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
    });
    assert!(call(&code, "", &go).is_ok());

    // Not a plugin: an answer, not a hang.
    let broken = file("broken", b"\0asm");
    assert!(call(&broken, "", &go).unwrap().result.is_err());
    for path in [code, endless, broken] {
        std::fs::remove_file(path).unwrap();
    }
    plugins::forget();
}

/// How long a call takes with a new helper and with one that was kept. For people:
/// `KNURL_PLUGIN=file.wasm cargo test --release -p plugin-host --test helper -- --ignored
/// --nocapture`, with the example plugin.
#[test]
#[ignore = "a measurement"]
fn time_calls() {
    let code = PathBuf::from(std::env::var_os("KNURL_PLUGIN").unwrap());
    let go = AtomicBool::new(false);
    let request = |lines: usize| Request {
        root: None,
        call: Call::Command {
            command: "status".into(),
            input: Input {
                text: "some words here\n".repeat(lines),
                ..Input::default()
            },
        },
    };
    let time = |lines: usize, fresh: bool| {
        let mut times: Vec<_> = (0..30)
            .map(|_| {
                if fresh {
                    plugins::forget();
                }
                let request = request(lines);
                let started = Instant::now();
                let reply = plugins::call(Path::new(HELPER), &code, &request, &go).unwrap();
                assert!(reply.result.is_ok(), "{reply:?}");
                started.elapsed()
            })
            .collect();
        times.sort_unstable();
        times[times.len() / 2]
    };
    for lines in [10, 1000, 60_000] {
        let (new, kept) = (time(lines, true), time(lines, false));
        println!("{} KB: new {new:?}, kept {kept:?}", lines * 16 / 1024);
    }
}
