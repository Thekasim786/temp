//! Plugins written by hand in WebAssembly's text form, mostly badly behaved ones.

use std::path::PathBuf;

use plugins::{Input, Selection};

use super::*;

mod made;
use made::{module, plugin};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("knurl-plugin-host-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::write(dir.join("root").join("a.txt"), "inside").unwrap();
        std::fs::write(dir.join("secret.txt"), "outside").unwrap();
        Self(dir)
    }

    fn file(&self, code: &[u8]) -> PathBuf {
        let path = self.0.join("plugin.wasm");
        std::fs::write(&path, code).unwrap();
        path
    }

    fn call(&self, code: &[u8], may_read: bool, call: Call) -> Result<Answer, String> {
        let request = Request {
            root: may_read.then(|| self.0.join("root")),
            call,
        };
        let plugin = Prepared::new(&self.file(code))?;
        plugin.run(request, Duration::from_millis(500))?.result
    }

    fn run(&self, code: &[u8], may_read: bool) -> Result<Output, String> {
        match self.call(code, may_read, go())? {
            Answer::Command(output) => Ok(output),
            other => panic!("{other:?}"),
        }
    }
}

/// The command `go` for a small document.
fn go() -> Call {
    Call::Command {
        command: "go".into(),
        input: Input {
            language: "plaintext".into(),
            text: "héllo".into(),
            selections: vec![Selection { start: 0, end: 0 }],
            ..Input::default()
        },
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_plugin_gets_the_text_and_answers_with_edits() {
    let folder = Folder::new("good");
    // One edit at 128: replaces the first byte by the whole text.
    let code = plugin(
        "",
        "(i32.store (i32.const 20) (i32.const 128))
         (i32.store (i32.const 24) (i32.const 1))
         (i32.store (i32.const 132) (i32.const 1))
         (i32.store (i32.const 136) (local.get 7))
         (i32.store (i32.const 140) (local.get 8))
         (i32.const 16)",
    );
    let output = folder.run(&code, false).unwrap();
    let edit = Edit {
        start: 0,
        end: 1,
        text: "héllo".into(),
    };
    assert_eq!(output.edits, [edit]);
    assert_eq!(output.message, None);
    check(&folder.file(&code), false, false).unwrap();
    assert!(check(&folder.file(&code), true, false).is_err());
    let tool = Call::Tool {
        name: "x".into(),
        arguments: "{}".into(),
    };
    let err = folder.call(&code, false, tool).unwrap_err();
    assert!(err.contains("no tools"), "{err}");
}

#[test]
fn a_tool_answers_with_text() {
    let folder = Folder::new("tool");
    // Answers with its arguments; without any, with an error.
    let code = module(
        "plugin-with-tools",
        "",
        "(i32.const 16)",
        r#"(func (export "call-tool") (param i32 i32 i32 i32) (result i32)
            (if (i32.eqz (local.get 3))
                (then (return (call $fail (i32.const 1024) (i32.const 5)))))
            (i32.store (i32.const 20) (local.get 2))
            (i32.store (i32.const 24) (local.get 3))
            (i32.const 16))"#,
    );
    check(&folder.file(&code), true, false).unwrap();
    let call = |arguments: &str| {
        let tool = Call::Tool {
            name: "echo".into(),
            arguments: arguments.into(),
        };
        folder.call(&code, false, tool)
    };
    let answer = Answer::Tool(r#"{"a":"é"}"#.into());
    assert_eq!(call(r#"{"a":"é"}"#), Ok(answer));
    assert_eq!(call(""), Err("a.txt".into()));
    // It still has its commands.
    assert_eq!(folder.run(&code, false), Ok(Output::default()));
}

#[test]
fn a_view_answers_with_rows() {
    let folder = Folder::new("view");
    // One row at 2048, named like the view; its click opens line 7 of a.txt. For the view
    // "?" it says that there are a hundred thousand.
    let code = module(
        "plugin-with-views",
        "",
        "(i32.const 16)",
        r#"(func (export "view")
            (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
            (if (i32.eqz (local.get 1))
                (then (return (call $fail (i32.const 1024) (i32.const 5)))))
            (i32.store (i32.const 2048) (local.get 2))
            (i32.store (i32.const 2052) (local.get 0))
            (i32.store (i32.const 2056) (local.get 1))
            (i32.store8 (i32.const 2084) (i32.const 1))
            (i32.store8 (i32.const 2092) (i32.const 1))
            (i32.store (i32.const 2096) (i32.const 1024))
            (i32.store (i32.const 2100) (i32.const 5))
            (i32.store (i32.const 2104) (i32.const 7))
            (i32.store8 (i32.const 2108) (i32.const 1))
            (i32.store (i32.const 20) (i32.const 2048))
            (i32.store (i32.const 24) (i32.const 1))
            (if (i32.eq (i32.load8_u (local.get 0)) (i32.const 63))
                (then (i32.store (i32.const 24) (i32.const 1000000000))))
            (i32.const 16))"#,
    );
    let path = folder.file(&code);
    check(&path, false, true).unwrap();
    assert!(check(&path, true, true).is_err() && check(&path, true, false).is_err());
    let call = |view: &str, input: Option<Input>| {
        let view = view.into();
        folder.call(&code, false, Call::View { view, input })
    };
    let row = |depth| Row {
        depth,
        label: "partés".into(),
        click: Some(Click::Open {
            file: Some("a.txt".into()),
            line: 7,
        }),
        open: true,
        ..Row::default()
    };
    assert_eq!(call("partés", None), Ok(Answer::View(vec![row(0)])));
    // Here the depth says whether there was a document.
    let answer = call("partés", Some(Input::default()));
    assert_eq!(answer, Ok(Answer::View(vec![row(1)])));
    assert_eq!(call("", None), Err("a.txt".into()));
    assert!(call("?", None).unwrap_err().contains("crashed"));

    let without = plugin("", "(i32.const 16)");
    assert!(check(&folder.file(&without), false, true).is_err());
    let view = Call::View {
        view: "x".into(),
        input: None,
    };
    let err = folder.call(&without, false, view).unwrap_err();
    assert!(err.contains("no views"), "{err}");
}

/// One helper runs a plugin again and again: nothing of one call may reach the next, and a
/// call that was stopped must not stop the ones after it.
#[test]
fn calls_know_nothing_of_each_other() {
    let folder = Folder::new("again");
    // Fails if the byte it writes is there already; runs forever for an empty text.
    let code = plugin(
        "",
        "(if (i32.eqz (local.get 8)) (then (loop (br 0))))
         (if (i32.load8_u (i32.const 900)) (then unreachable))
         (i32.store8 (i32.const 900) (i32.const 1))
         (i32.const 16)",
    );
    let plugin = Prepared::new(&folder.file(&code)).unwrap();
    let request = |call| Request { root: None, call };
    let endless = || Call::Command {
        command: "go".into(),
        input: Input::default(),
    };
    for _ in 0..3 {
        let reply = plugin
            .run(request(endless()), Duration::from_millis(50))
            .unwrap();
        assert!(reply.result.unwrap_err().contains("did not finish"));
        for _ in 0..20 {
            let reply = plugin.run(request(go()), Duration::from_secs(5)).unwrap();
            assert_eq!(reply.result, Ok(Answer::Command(Output::default())));
        }
    }
}

#[test]
fn an_endless_plugin_is_stopped() {
    let folder = Folder::new("endless");
    let err = (folder.run(&plugin("", "(loop (br 0)) unreachable"), false)).unwrap_err();
    assert!(err.contains("did not finish"), "{err}");
}

#[test]
fn a_crash_and_a_wrong_answer_are_only_errors() {
    let folder = Folder::new("crash");
    for body in [
        "unreachable",
        // Without end into itself.
        "(call $fail (i32.const 0) (i32.const -1))",
        // An answer outside its memory.
        "(i32.const -16)",
        // Two billion edits.
        "(i32.store (i32.const 24) (i32.const 0x7fffffff)) (i32.const 16)",
        // Neither a success nor an error.
        "(i32.store8 (i32.const 16) (i32.const 7)) (i32.const 16)",
    ] {
        let err = folder.run(&plugin("", body), false).unwrap_err();
        assert!(err.contains("crashed"), "{body}: {err}");
    }
}

#[test]
fn memory_has_a_limit() {
    let folder = Folder::new("memory");
    // Takes 1 MB at a time until there is no more, and tells how many pages it got.
    let code = plugin(
        "",
        "(loop (br_if 0 (i32.ne (memory.grow (i32.const 16)) (i32.const -1))))
         (if (i32.gt_u (memory.size) (i32.const 2048)) (then unreachable))
         (if (i32.lt_u (memory.size) (i32.const 2000)) (then unreachable))
         (i32.const 16)",
    );
    assert_eq!(folder.run(&code, false), Ok(Output::default()));
}

#[test]
fn files_need_permission_and_stay_in_the_folder() {
    const READ: &str = r#"(import "knurl:plugin/workspace@1.0.0" "read-file"
        (func $read (param i32 i32 i32)))"#;
    // Answers with an error whose words are what the reading gave.
    let read = |at: u32, len: u32| {
        plugin(
            READ,
            &format!(
                "(call $read (i32.const {at}) (i32.const {len}) (i32.const 256))
                 (call $fail (i32.load (i32.const 260)) (i32.load (i32.const 264)))"
            ),
        )
    };
    let folder = Folder::new("files");
    let (inside, outside) = (read(1024, 5), read(1040, 13));
    assert_eq!(folder.run(&inside, true).unwrap_err(), "inside");
    let err = folder.run(&inside, false).unwrap_err();
    assert!(err.contains("may not read"), "{err}");
    let err = folder.run(&outside, true).unwrap_err();
    assert!(err.contains("may not use"), "{err}");
    assert_ne!(err, "outside");
}

#[test]
fn a_plugin_that_wants_more_is_refused() {
    let folder = Folder::new("more");
    let wasi = r#"(import "wasi_snapshot_preview1" "fd_write"
        (func (param i32 i32 i32 i32) (result i32)))"#;
    // Without the notes of our interface, and with something that is not in it.
    let bare = wat::parse_str(format!(r#"(module {wasi} (memory (export "memory") 1))"#)).unwrap();
    let component = wat::parse_str(r#"(component (import "wasi:sockets/tcp@0.2.0" (instance)))"#);
    for code in [
        bare,
        plugin(wasi, "(i32.const 16)"),
        component.unwrap(),
        wat::parse_str("(component)").unwrap(),
        b"\0asm".to_vec(),
        b"\0asm\x01\0\0\0garbage".to_vec(),
        Vec::new(),
    ] {
        let path = folder.file(&code);
        let err = check(&path, false, false).unwrap_err();
        assert!(!err.is_empty() && !err.contains('\n'), "{err}");
    }
}
