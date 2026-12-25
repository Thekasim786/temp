//! Debuggers of extensions: what is read of them, and what the host does for the editor
//! around a session (its side of ADR-045).

use std::process::Command;

use super::*;
use crate::tests::Dir;
use crate::{NODE_PROBE, install, load};

macro_rules! file {
    ($path:literal) => {
        include_str!(concat!("../../host/tests/", $path))
    };
}
const DEBUGS: [(&str, &str); 3] = [
    ("extension/package.json", file!("debugger/package.json")),
    ("extension/main.js", file!("debugger/main.js")),
    ("extension/adapter.js", file!("debugger/adapter.js")),
];

#[test]
fn a_debugger_is_read_with_the_program() {
    let dir = Dir::new();
    let folder = dir.0.join("extensions");
    let extension = install(&folder, &dir.package(&DEBUGS), true).unwrap();
    let program = extension.program.as_ref().unwrap();
    let [mock] = program.debuggers.as_slice() else {
        panic!("{:?}", program.debuggers)
    };
    assert_eq!(
        (mock.kind.as_str(), mock.label.as_deref()),
        ("mock", Some("Mock Debug"))
    );
    assert_eq!(mock.program.as_deref(), Some("adapter.js"));
    assert_eq!(mock.languages, ["sample"]);
    assert_eq!(mock.variable("AskForName"), Some("debugs.name"));
    assert_eq!(mock.initial[0]["name"], "Ask for file name");
    assert!(program.waits_for("onDebugResolve:mock"));
    assert!(extension.left_out.is_empty(), "{:?}", extension.left_out);
    let kept = kept_at(&folder, "test.debugs").unwrap();
    let (node, args) = mock
        .command(&kept, Some(Path::new("node")), |_| None)
        .unwrap();
    assert_eq!(node, Path::new("node"));
    assert!(args[0].ends_with("adapter.js"), "{args:?}");

    // One converted before debuggers were read gets them now.
    let stored = file_of(&folder, "test.debugs").unwrap();
    let mut old = extension.clone();
    let program = old.program.as_mut().unwrap();
    program.debuggers.clear();
    program.events.retain(|event| !event.starts_with("onDebug"));
    old.left_out.push(OLD_DEBUGGERS.into());
    std::fs::write(&stored, serde_json::to_string(&old).unwrap()).unwrap();
    assert_eq!(load(&folder).0, std::slice::from_ref(&extension));

    // Without programs, nothing of it works here.
    assert!(install(&dir.0.join("other"), &dir.package(&DEBUGS), false).is_err());
}

/// Runs the extension of the tests in a host with `access` and the driver that plays the
/// editor, and gives what the driver heard. `None` without a Node.js that has the
/// permission model.
fn run(access: Access) -> Option<String> {
    let node = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|path| path.is_file())?;
    let answer = Command::new(&node).args(["-e", NODE_PROBE]).output().ok()?;
    let limits = NodeLimits::parse(&String::from_utf8_lossy(&answer.stdout))?;

    let dir = Dir::new();
    let folder = dir.0.join("extensions");
    install(&folder, &dir.package(&DEBUGS), true).unwrap();
    let root = dir.0.join("project");
    std::fs::create_dir(&root).unwrap();
    let ids = ["test.debugs".to_owned()];
    let mut start = start(&folder, access, &ids, Some(&root), Some(limits)).unwrap();
    start.options.insert("settings", json!({}));
    start.options.insert("dark", json!(true));
    start.options.insert("noPages", json!("they are off"));
    let driver = dir.0.join("debug_driver.cjs");
    std::fs::write(&driver, file!("debug_driver.cjs")).unwrap();
    let how = dir.0.join("how.json");
    let about = json!({
        "host": write_host(&folder).unwrap(), "node": node,
        "args": start.arguments, "options": start.options,
    });
    std::fs::write(&how, about.to_string()).unwrap();
    let out = Command::new(&node).args([&driver, &how]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    println!("{text}{}", String::from_utf8_lossy(&out.stderr));
    Some(text)
}

#[track_caller]
fn has(out: &str, parts: &[&str]) {
    for part in parts {
        assert!(out.contains(part), "{part} in\n{out}");
    }
}

/// What both hosts do alike.
const ALIKE: [&str; 22] = [
    // Configurations for a new launch.json: not those for the list, nor junk.
    r#"knurl/debugProvide={"configurations":[{"type":"mock","request":"launch","name":"Provided"}],"touched":true}"#,
    // F5 without launch.json: the provider makes one; who changed it is said.
    r#"knurl/debugResolve={"config":{"type":"mock","request":"launch","name":"From file","program":"${file}","who":"${command:AskForName}"},"touched":["test.debugs"]}"#,
    r#"knurl/debugResolve={"cancel":true,"by":"test.debugs"}"#,
    r#"knurl/debugResolve={"open":true,"by":"test.debugs"}"#,
    // Another type: only the provider for all of them, which changes nothing.
    r#"knurl/debugResolve={"config":{"type":"other","name":"theirs"},"touched":[]}"#,
    r#"knurl/debugResolve={"config":{"type":"mock","name":"done","after":true},"touched":["test.debugs"]}"#,
    "knurl/debugResolve=error this is not a debug configuration",
    r#"knurl/debugVariable={"value":"Ann of From file","by":"test.debugs"}"#,
    "knurl/debugVariable=null",
    r#"knurl/debugAdapter={"use":"contributed"}"#,
    // Sessions, as the editor tells of them.
    r#""text":"started S mock inline project""#,
    r#""text":"active S""#,
    r#""text":"custom S mine 7""#,
    r#""text":"breakpoints +a.sample:2 - ~ 1""#,
    r#""text":"breakpoints +a.sample:9 - ~y 2""#,
    r#""text":"breakpoints + -a.sample:2 ~ 1""#,
    r#""text":"ended S none""#,
    r#"knurl/debugConsole={"text":"hello console\n"}"#,
    // Started and stopped through the editor, which decides.
    r#"knurl/startDebugging={"extension":"test.debugs","noDebug":false,"parent":null,"configuration":{"type":"mock","request":"launch","name":"Started"}}"#,
    r#"knurl/startDebugging={"extension":"test.debugs","noDebug":true,"parent":null,"name":"From launch.json"}"#,
    r#""text":"start true true""#,
    r#"knurl/changeBreakpoints={"extension":"test.debugs","add":true,"breakpoints":[{"path":"#,
];

#[test]
fn a_debugger_with_limits_completes_configurations_only() {
    let Some(out) = run(Access::Limited) else {
        eprintln!("skipped: no Node.js 22.13 or later");
        return;
    };
    has(&out, &ALIKE);
    has(
        &out,
        &[
            r#"knurl/denied={"extension":"test.debugs","what":"start its debugger"}"#,
            "knurl/debugAdapter=error this extension may not start debuggers",
            r#"knurl/denied={"extension":"test.debugs","what":"talk to debug sessions"}"#,
            r#""text":"request: this extension may not talk to debug sessions""#,
            r#"knurl/missing={"extension":"test.debugs","what":"watching what its debugger says"}"#,
            r#"knurl/missing={"extension":"test.debugs","what":"breakpoints on functions"}"#,
            r#""text":"twice: a debug adapter factory for 'mock' is registered already""#,
            "exit=0",
        ],
    );
    assert!(!out.contains("knurl/debugMessage"), "{out}");
    assert!(!out.contains("knurl/debugRequest"), "{out}");
}

#[test]
fn a_debugger_with_full_access_brings_its_adapter() {
    let Some(out) = run(Access::Full) else {
        eprintln!("skipped: no Node.js 22.13 or later");
        return;
    };
    has(&out, &ALIKE);
    has(
        &out,
        &[
            r#"knurl/debugAdapter={"use":"inline"}"#,
            r#"knurl/debugAdapter={"use":"server","port":4711,"host":"localhost"}"#,
            r#"knurl/debugAdapter={"use":"executable","command":"node","args":["adapter.js","3"],"cwd":"/x","env":{"A":"1"}}"#,
            "knurl/debugAdapter=error Knurl can't reach debug adapters on named pipes",
            r#"knurl/missing={"extension":"test.debugs","what":"debug adapters on named pipes"}"#,
            r#""text":"given node"#,
            r#" adapter.js","modal""#,
            r#"knurl/debugMessage={"session":"inline","message":{"seq":1,"type":"response","request_seq":1,"success":true,"command":"initialize","body":{"supportsConfigurationDoneRequest":true}}}"#,
            r#""text":"inline adapter gone""#,
            r#"knurl/debugRequest={"session":"inline","command":"evaluate","arguments":{"expression":"1 + 1"}}"#,
            r#""text":"evaluated 2""#,
            r#"knurl/stopDebugging={"session":"inline"}"#,
            "exit=0",
        ],
    );
    assert!(!out.contains("knurl/denied"), "{out}");
}
