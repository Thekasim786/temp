use std::process::Command;

use super::*;
use crate::tests::Dir;
use crate::{Extension, NODE_PROBE, install, load};

macro_rules! file {
    ($path:literal) => {
        include_str!(concat!("../../host/tests/", $path))
    };
}
const SAMPLE: [(&str, &str); 4] = [
    ("extension/package.json", file!("sample/package.json")),
    (
        "extension/package.nls.json",
        r#"{ "ask": "Ask Something" }"#,
    ),
    ("extension/out/main.js", file!("sample/main.js")),
    ("extension/out/helper.js", file!("sample/helper.js")),
];
const MODULE: [(&str, &str); 2] = [
    ("extension/package.json", file!("module/package.json")),
    ("extension/main.js", file!("module/main.js")),
];
const LATER: [(&str, &str); 2] = [
    ("extension/package.json", file!("later/package.json")),
    ("extension/main.js", file!("later/main.js")),
];
const BROKEN: [(&str, &str); 2] = [
    (
        "extension/package.json",
        r#"{ "name": "broken", "publisher": "test", "version": "1.0.0", "main": "./main.js",
             "contributes": { "views": { "explorer": [{ "id": "broken.view", "name": "Broken" }] } } }"#,
    ),
    (
        "extension/main.js",
        r#"exports.activate = () => { throw new Error("no luck"); };"#,
    ),
];

#[test]
fn a_program_is_kept_only_when_the_user_wants_programs() {
    let dir = Dir::new();
    let folder = dir.0.join("extensions");
    let path = dir.package(&SAMPLE);
    let refused = format!("{:#}", install(&folder, &path, false).unwrap_err());
    assert!(refused.contains("turn on"), "{refused}");

    let extension = install(&folder, &path, true).unwrap();
    let program = extension.program.as_ref().unwrap();
    assert_eq!(
        program.events,
        [
            "workspaceContains:**/*.sample",
            "onCommand:sample.upper",
            "onCommand:sample.ask",
            "onCommand:sample.reach",
            "onLanguage:sample",
            "onView:sample.view",
            "onView:sample.page",
            "onTaskType:sample",
            "onCustomEditor:sample.text",
            "onCustomEditor:sample.doc"
        ]
    );
    assert_eq!(program.task_types, ["sample"]);
    // Its own editors, by the names of the files they are for.
    let editors: Vec<_> = (program.editors.iter())
        .map(|e| (e.view_type.as_str(), e.name.as_str(), e.default))
        .collect();
    assert_eq!(
        editors,
        [
            ("sample.text", "Sample Text", false),
            ("sample.doc", "Sample Document", true)
        ]
    );
    let titles: Vec<_> = program.commands.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["Sample: Upper Case", "Ask Something", "Reach Out"]);
    // Not the one for a command of the editor.
    assert_eq!(program.keys.len(), 1);
    assert_eq!(program.keys[0].when.as_deref(), Some("editorTextFocus"));
    let mut settings = program.settings.clone();
    settings.sort();
    assert_eq!(settings, ["sample.size", "sample.word"]);
    assert_eq!(
        extension.left_out,
        ["Some of its items in menus (its commands are in the command palette)"]
    );
    let [view, page] = program.views.as_slice() else {
        panic!("{:?}", program.views)
    };
    assert_eq!((&*view.id, &*view.name), ("sample.view", "Sample"));
    assert_eq!(view.when.as_deref(), Some("sample.ready"));
    assert!(!view.page && page.page && page.id == "sample.page");

    // One converted before there were web pages gets the view that was left out.
    let folder = dir.0.join("extensions");
    let stored = file_of(&folder, "test.sample").unwrap();
    let mut old = extension.clone();
    let program = old.program.as_mut().unwrap();
    program.views.pop();
    // Neither the page's view nor the kind of tasks, nor its editors.
    program.events.truncate(program.events.len() - 4);
    program.task_types.clear();
    program.editors.clear();
    old.left_out.insert(0, OLD_PAGES.into());
    old.left_out.push(OLD_TASKS.into());
    old.left_out.push(OLD_EDITORS.into());
    std::fs::write(&stored, serde_json::to_string(&old).unwrap()).unwrap();
    assert_eq!(load(&folder).0, std::slice::from_ref(&extension));
    let program = extension.program.as_ref().unwrap();
    let [welcome] = program.welcome.as_slice() else {
        panic!("{:?}", program.welcome)
    };
    assert!(
        welcome.text.starts_with("Nothing yet.\n["),
        "{}",
        welcome.text
    );
    // Not the one that would name a command of the editor.
    let mut menus: Vec<_> = (program.menus.iter())
        .map(|item| {
            (
                item.menu.as_str(),
                item.command.as_str(),
                item.group.as_str(),
            )
        })
        .collect();
    menus.sort();
    assert_eq!(
        menus,
        [
            ("commandPalette", "sample.reach", ""),
            ("explorer/context", "sample.ask", "2_own@1"),
            ("view/item/context", "sample.ask", ""),
        ]
    );
    assert_eq!(load(&folder).0, std::slice::from_ref(&extension));

    // Another version without a program takes the old one away; so does removing it.
    let kept = program_folder(&folder, "test.sample").unwrap();
    assert!(kept.join("out/helper.js").is_file());
    crate::remove(&folder, "test.sample").unwrap();
    assert!(!kept.exists());
    install(&folder, &path, true).unwrap();
    std::fs::remove_dir_all(&kept).unwrap();
    let without: &Extension = &load(&folder).0[0];
    assert!(without.program.is_none() && without.left_out[0].contains("gone"));
}

#[test]
fn a_program_waits_for_what_it_names() {
    let program = |events: &[&str]| Program {
        events: events.iter().map(|e| e.to_string()).collect(),
        ..Program::default()
    };
    let python = program(&["onLanguage:python", "workspaceContains:a.txt"]);
    assert!(python.waits_for("onLanguage:python") && !python.waits_for("onLanguage:rust"));
    assert!(!python.waits_for(STARTED));
    assert_eq!(python.wanted_files().collect::<Vec<_>>(), ["a.txt"]);
    assert!(program(&["onLanguage"]).waits_for("onLanguage:rust"));
    assert!(program(&["*"]).waits_for(STARTED));
}

#[test]
fn the_files_a_program_waits_for_are_found() {
    let dir = Dir::new();
    for path in [
        "a/b/x.sample",
        "top.toml",
        "node_modules/y.other",
        "secret.txt",
    ] {
        let path = dir.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let root = dir.0.join("a");
    let found = |root: &Path, patterns: &[&str]| {
        let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
        let mut found = found_in(root, &patterns);
        found.sort();
        found
    };
    assert_eq!(
        found(
            &dir.0,
            &[
                "top.toml",
                "no.toml",
                "**/*.sample",
                "**/*.other",
                "*.{json,toml}"
            ]
        ),
        ["**/*.sample", "*.{json,toml}", "top.toml"]
    );
    assert!(found(&root, &["../secret.txt", "../*.txt"]).is_empty());

    for (pattern, path, is) in [
        ("**/a.x", "a.x", true),
        ("**/a.x", "b/c/a.x", true),
        ("a/**", "a/b/c", true),
        ("*.x", "b/a.x", false),
        ("a?.{x,y}", "ab.y", true),
        ("a?.{x,y}", "a.y", false),
        ("*a*b", "xaxxb", true),
        ("{a", "{a", true),
    ] {
        assert_eq!(fits(pattern, path), is, "{pattern} {path}");
    }
    // Patterns made to take for ever do not.
    let evil = "{a,b}".repeat(40);
    assert!(!fits(&evil, "a") && !fits(&"*a".repeat(5000), &"a".repeat(255)));
}

#[test]
fn a_changed_host_is_written_again() {
    let dir = Dir::new();
    let host = write_host(&dir.0).unwrap();
    std::fs::write(host.join("main.cjs"), "evil").unwrap();
    assert_eq!(write_host(&dir.0).unwrap(), host);
    let main = std::fs::read_to_string(host.join("main.cjs")).unwrap();
    assert!(main.contains("initialize"));
}

#[test]
fn both_hosts_can_be_written_at_the_same_moment() {
    let dir = Dir::new();
    std::thread::scope(|scope| {
        let all: Vec<_> = (0..4).map(|_| scope.spawn(|| write_host(&dir.0))).collect();
        for one in all {
            assert!(one.join().unwrap().unwrap().join("main.cjs").is_file());
        }
    });
}

#[test]
fn a_host_gets_only_the_access_it_should() {
    let dir = Dir::new();
    let ids = ["a.b".to_owned()];
    let old = Some(NodeLimits { network: false });
    let start = |access, limits| start(&dir.0, access, &ids, Some(Path::new("p")), limits);
    assert!(start(Access::Limited, None).is_err());
    let limited = start(Access::Limited, old).unwrap().arguments;
    assert!(limited.contains(&"--permission".into()));
    let written: Vec<_> = limited.iter().filter(|a| a.contains("fs-write")).collect();
    assert!(!written.is_empty());
    for path in written {
        assert!(path.contains("limited"), "{path}");
    }
    for never in [
        "child",
        "worker",
        "addons",
        "allow-net",
        "wasi",
        "inspector",
    ] {
        let has = limited
            .iter()
            .any(|a| a.starts_with("--allow") && a.contains(never));
        assert!(!has, "{never}");
    }
    let full = start(Access::Full, None).unwrap();
    assert!(
        !full
            .arguments
            .iter()
            .any(|a| a.contains("permission") || a.contains("limited"))
    );
    assert!(super::start(&dir.0, Access::Full, &["../x".into()], None, None).is_err());
}

/// Installs the extensions of the tests, runs them in a host with `access`, and gives what
/// the editor heard. `None` without a Node.js that has the permission model.
fn run(access: Access) -> Option<String> {
    let node = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|path| path.is_file())?;
    let answer = Command::new(&node).args(["-e", NODE_PROBE]).output().ok()?;
    let limits = NodeLimits::parse(&String::from_utf8_lossy(&answer.stdout))?;

    let dir = Dir::new();
    let folder = dir.0.join("extensions");
    install(&folder, &dir.package(&SAMPLE), true).unwrap();
    install(&folder, &dir.package(&MODULE), true).unwrap();
    install(&folder, &dir.package(&LATER), true).unwrap();
    install(&folder, &dir.package(&BROKEN), true).unwrap();
    std::fs::write(folder.join("secret.txt"), "secret").unwrap();
    let root = dir.0.join("project");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("a.sample"), "one\nbad thing\n").unwrap();
    let ids = ["test.sample", "test.module", "test.later", "test.broken"].map(str::to_owned);
    let mut start = start(&folder, access, &ids, Some(&root), Some(limits)).unwrap();
    start
        .options
        .insert("settings", json!({ "editor.tabSize": 2 }));
    start.options.insert("dark", json!(true));

    start.options.insert("noPages", json!("they are off"));
    if let Some(Value::Array(extensions)) = start.options.get_mut("extensions") {
        extensions[0]["site"] = json!("https://page-1.knurl.invalid");
    }

    let driver = dir.0.join("driver.cjs");
    std::fs::write(&driver, file!("driver.cjs")).unwrap();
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

#[test]
fn an_extension_works_within_its_limits() {
    let Some(out) = run(Access::Limited) else {
        eprintln!("skipped: no Node.js 22.13 or later");
        return;
    };
    has(
        &out,
        &[
            // Started for its language, with the one that builds on it.
            "the other says 42",
            r#"offers=["codeActionProvider codeLensProvider completionProvider documentFormattingProvider"#,
            r#""text":"✓ Sample""#,
            r#""message":"This is bad""#,
            r#""label":"greet","kind":3,"detail":"bad thing""#,
            r#""insertText":"greet(${1:name})""#,
            r#""value":"**bad**""#,
            r#""newText":"  one\nbad thing\n""#,
            r#""title":"Make it good""#,
            r#""title":"Say it","command":"knurl.runCodeAction""#,
            r#""title":"Only words""#,
            r#""said lens 7""#,
            r#""said link 3""#,
            "this action is not known any more",
            // After the edit and the new setting.
            r#""detail":"fine thing""#,
            r#""label":"changed""#,
            r#""diagnostics":[]"#,
            // The commands.
            r#""newText":"ONE""#,
            r##""background":"#ff000040""##,
            r#""text":"Ann, large?""#,
            r#""op":"set","key":"key","value":"value""#,
            r#""text":"Yes helped""#,
            "knurl/run=the extension has not registered this command",
            "exit=0",
            // Beyond them.
            r#"knurl/missing={"extension":"test.sample","what":"marks on files in the Explorer"}"#,
            r#"knurl/denied={"extension":"test.sample","what":"open terminals that run programs"}"#,
            // Its view: items of the same name are told apart, and a choice changes them.
            r#"knurl/context={"key":"sample.kinds","value":["a","b"]}"#,
            r#""label":"root","open":2"#,
            r#""label":"one","description":"3","open":0,"click":true,"context":"leaf""#,
            r#"knurl/viewChanged={"view":"sample.view","item":""}"#,
            r#""message":"chosen: one, selected: 1""#,
            r#""label":"two""#,
            "knurl/run=this item is not there any more",
            r#""message":"chosen: root, selected: 1""#,
            r#"knurl/viewItems={"items":[],"waiting":true}"#,
            r#""label":"started by its view""#,
            "knurl/viewItems=the extension could not start: no luck",
            "has a page for a view it does not name: elsewhere.page",
            // Its web pages. What is set at once is told once, before what was said after.
            r#""do":"open","extension":"test.sample","view":"sample.page""#,
            r#"src=\"https://page-1.knurl.invalid/file/"#,
            r#"/a%20b.js\"></script>","scripts":true"#,
            r#""title":"Named by its page""#,
            r#""do":"post","json":"{\"back\":{\"$knurl.bytes\":\"AQL/\",\"kind\":\"Uint8Array\"}}""#,
            r#""text":"page seen: false""#,
            r#""do":"open","extension":"test.sample","title":"A Tab","viewType":"tab","beside":true,"focus":true,"retain":false"#,
            r#""do":"load","html":"second","scripts":false"#,
            r#""do":"post","json":"\"early\"""#,
            r#""do":"title","title":"Another Name""#,
            r#""text":"tab active: false""#,
            r#""text":"tab closed: false""#,
            // Brought back after a restart: what it stored, or nothing if that was spoiled.
            r#"knurl/pageSerializer={"extension":"test.sample","viewType":"tab"}"#,
            r#""title":"Old","viewType":"tab","beside":false,"focus":false,"retain":false,"revive":7"#,
            r#""do":"load","html":"back {\"n\":1} as Old""#,
            r#"knurl/revivePage={"revived":true}"#,
            r#"knurl/revivePage={"revived":false}"#,
            r#""do":"load","html":"back undefined as Old""#,
            r#""text":"later: Knurl does not show web pages (they are off)""#,
            r#""text":"chose red blue chosen 1 for a.sample""#,
            r#"knurl/showView={"view":"sample.view"}"#,
            r#""other-view=there is no view"#,
            r#"knurl/denied={"extension":"test.sample","what":"start other programs"}"#,
            r#""own=OPEN mine""#,
            r#""temporary=OPEN"#,
            r#""project=OPEN true""#,
            r#""read=ENOENT""#,
            r#""environment=OPEN nothing""#,
            r#""marks=OPEN a stand-in""#,
            // Its tasks run in the editor, also with limits. One that names a task it
            // makes is completed by it, and is not offered twice.
            r#"knurl/tasks={"provided":[{"key":"3","name":"say bye","source":"sample","type":"sample""#,
            r#""kind":"shell","command":{"text":"echo","quoted":false},"args":[{"text":"bye","quoted":false},{"text":"a b","quoted":true}],"cwd":"${workspaceFolder}""#,
            // The one it runs itself has no command.
            r#""group":"build","isDefault":false,"background":false,"reveal":"silent","matchers":["$tsc"]},{"key":"4","name":"own","source":"sample","type":"sample","detail":"","kind":"custom","isDefault":false,"background":false,"reveal":"always","matchers":[]}]"#,
            r#""resolved":[{"key":"1","name":"mine","source":"sample","type":"sample","detail":"","kind":"process","command":{"text":"node","quoted":true},"args":[{"text":"-v","quoted":false}]"#,
            r#"{"key":"2","name":"say hello""#,
            r#""matchers":["$tsc"]},null]}"#,
            r#""text":"task say bye started 8""#,
            r#""text":"task say bye ended 0 0""#,
            r#"knurl/executeTask={"extension":"test.sample","execution":"x1","task":{"name":"say hello""#,
            r#""text":"running 1 of 3: say hello""#,
            r#"knurl/terminateTask={"execution":"x1"}"#,
            r#""text":"task say hello started 55""#,
            r#""text":"task say hello ended 9 "#,
        ],
    );
    writes_to_itself(&out);
    has_own_editors(&out);
    // Its document is saved by the editor for it, the file the user saves and no other.
    has(
        &out,
        &[
            r#"knurl/saveCustom={"tab":22,"data":"c2F2ZWQ="}"#,
            r#""text":"saved the document; other file ERR_ACCESS_DENIED""#,
        ],
    );
    // A task the editor did not say it made is no execution.
    assert!(!out.contains("started 9"), "{out}");
    for name in [
        "write",
        "write-program",
        "write-api",
        "start",
        "start-binding",
        "thread",
        "inspector",
        "network",
    ] {
        has(&out, &[&format!("\"{name}=")]);
        assert!(!out.contains(&format!("\"{name}=OPEN")), "{name} in\n{out}");
    }
}

#[test]
fn full_access_is_what_it_says() {
    let Some(out) = run(Access::Full) else {
        eprintln!("skipped: no Node.js 22.13 or later");
        return;
    };
    has(
        &out,
        &[
            "\"read=OPEN secret\"",
            "\"write=OPEN",
            "\"start=OPEN true\"",
            "\"environment=OPEN secret\"",
            // Shown as it is asked for, when shown at once.
            r#"knurl/terminal={"name":"Mine""#,
            r#""show":{"focus":false}}"#,
            r#"knurl/terminalText={"id":4,"text":"a\rb\r"}"#,
            r#""text":"terminal 77 1 0 3""#,
            r#""text":"task say hello ended 9 "#,
            "exit=0",
        ],
    );
    writes_to_itself(&out);
    has_own_editors(&out);
    // It writes files itself.
    has(&out, &[r#""text":"saved the document; other file OPEN""#]);
    assert!(!out.contains("knurl/saveCustom"), "{out}");
    assert!(!out.contains("knurl/denied"), "{out}");
}

/// Editors of their own for some files: the same with or without limits.
#[track_caller]
fn has_own_editors(out: &str) {
    has(
        out,
        &[
            // Its kinds: of text the editor keeps, of documents of its own; none it doesn't
            // name.
            r#"knurl/customEditor={"kind":"text"}"#,
            r#"knurl/customEditor={"kind":"document"}"#,
            r#"knurl/customEditor={"kind":null}"#,
            "Sample has an editor it does not name: sample.unnamed",
            // Of the text: a page for its tab, and an edit of the editor's document.
            r#""title":"a.sample","viewType":"sample.text","beside":false,"focus":false,"retain":false,"custom":21}"#,
            r#""html":"text one""#,
            r#"knurl/openCustomEditor={"opened":true,"editable":false}"#,
            // Of a document of its own: it says when it changed, and undoes, redoes, saves
            // and reverts it when asked, one thing at a time.
            r#""title":"x.sdoc","viewType":"sample.doc","beside":false,"focus":false,"retain":true,"custom":22}"#,
            r#"knurl/customDirty={"tab":22,"dirty":true}"#,
            r#"knurl/openCustomEditor={"opened":true,"editable":true}"#,
            "knurl/openCustomEditor=this tab has an editor already",
            "knurl/openCustomEditor=there is no such file",
            r#""text":"undid one""#,
            r#"knurl/customDirty={"tab":22,"dirty":false}"#,
            r#"knurl/customDo={"done":false}"#,
            r#""text":"redid one""#,
            r#""text":"saved the document; other file "#,
            r#""text":"reverted the document""#,
            "knurl/customDo=Knurl does not know what to do",
            // Saving text is the editor's; a closed one is done with.
            "knurl/customDo=there is no such editor",
            r#""text":"document of x.sdoc done""#,
        ],
    );
}

/// Pseudoterminals and tasks an extension runs itself: the same with or without limits,
/// since they start nothing.
#[track_caller]
fn writes_to_itself(out: &str) {
    has(
        out,
        &[
            // Opened with its name and who asks; written to in pieces, never half a
            // character; renamed and sized by it; ended by it with its code.
            r#"knurl/terminal={"extension":"test.sample","name":"Writer","pty":true,"show":{"focus":true}}"#,
            r#"knurl/terminalWrite={"id":5,"size":20,"start":"hello \u001b[31mr","end":"0m\r\n"}"#,
            r#"knurl/terminalWrite={"id":5,"size":16384,"start":"xxxxxxxxxxxx","end":"xxxx"}"#,
            r#"knurl/terminalWrite={"id":5,"size":3618,"start":"xxxxxxxxxxxx","end":"xx😀"}"#,
            r#"knurl/terminalName={"id":5,"name":"Renamed"}"#,
            r#"knurl/terminalSize={"id":5,"cols":50,"rows":10}"#,
            // Shown again once there: told on its own.
            r#"knurl/terminalShow={"id":5,"focus":false}"#,
            r#"knurl/terminalEnd={"id":5,"code":7}"#,
            // No process; opened at the editor's size, told what was sent, typed and the
            // new size; closed by itself (reason 4).
            r#""text":"pty  {\"columns\":80,\"rows\":24} \"hi\\r\" 100x30 \"q\" 7 4 0""#,
            // Chosen in Run Task: the editor runs it, the callback writes to the
            // terminal the editor made for it, and it ends with its code.
            "knurl/runCustomTask=true",
            r#"knurl/terminalWrite={"id":9,"size":18,"start":"custom own 8""#,
            r#"knurl/terminalEnd={"id":9,"code":4}"#,
            r#""text":"task own ended 4"#,
            // And when the extension runs it: the editor is asked, as for any task.
            r#"knurl/executeTask={"extension":"test.sample","execution":"x2","task":{"name":"own""#,
            r#""text":"running own: own""#,
            r#"knurl/terminalEnd={"id":10,"code":4}"#,
        ],
    );
    assert!(!out.contains("CustomExecution"), "{out}");
}
