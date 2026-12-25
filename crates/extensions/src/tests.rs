use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;

/// A folder of its own for a test, removed at the end.
pub(crate) struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("knurl-ext-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn package(&self, files: &[(&str, &str)]) -> PathBuf {
        let files: Vec<_> = files
            .iter()
            .map(|(n, text)| (*n, text.as_bytes()))
            .collect();
        self.package_of(&files)
    }

    pub fn package_of(&self, files: &[(&str, &[u8])]) -> PathBuf {
        let path = self.0.join("test.vsix");
        let mut zip = ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, bytes) in files {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

const MANIFEST: &str = r#"{
    // Comments are allowed.
    "name": "Demo", "publisher": "Me", "version": "1.2.3", "displayName": "%title%",
    "license": "MIT", "main": "./out/x.js",
    "contributes": {
        "themes": [
            { "label": "Demo Dark", "uiTheme": "vs-dark", "path": "./themes/dark.json" },
            { "label": "Gone", "uiTheme": "vs", "path": "./themes/gone.json" },
            { "label": "Outside", "uiTheme": "vs", "path": "../../secret.json" },
        ],
        "snippets": [{ "language": "python", "path": "./snippets.json" }],
        "iconThemes": [{ "id": "x", "label": "Demo Icons", "path": "./icons/x.json" }],
        "keybindings": [{ "key": "a" }],
    },
}"#;

#[test]
fn what_can_work_is_converted_and_the_rest_is_named() {
    let dir = Dir::new();
    let path = dir.package(&[
        ("extension/package.json", MANIFEST),
        ("extension/package.nls.json", r#"{ "title": "Demo Pack" }"#),
        (
            "extension/themes/dark.json",
            r##"{ "include": "./base.json", "colors": { "editor.background": "#123" },
                 "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#00ff00" } }] }"##,
        ),
        (
            "extension/themes/base.json",
            r##"{ "colors": { "editor.background": "#fff", "editor.foreground": "#eeeeee" },
                 "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#ff0000" } },
                                 { "scope": "string", "settings": { "foreground": "#0000ff" } }] }"##,
        ),
        (
            "extension/snippets.json",
            r#"{ "Main": { "prefix": "main", "body": ["if x:", "\t$0"] } }"#,
        ),
        (
            "extension/icons/x.json",
            r#"{ "iconDefinitions": { "a": { "iconPath": "./a.svg" }, "b": { "iconPath": "b.svg" },
                                      "a2": { "iconPath": "a.svg" }, "no": { "iconPath": "../../x" } },
                 "file": "a", "folder": "gone", "folderExpanded": "no",
                 "fileExtensions": { "TS": "a2", "js": "b", "": "a" },
                 "fileNames": { "x/y": "a" }, "light": { "file": "a2" } }"#,
        ),
        (
            "extension/icons/a.svg",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"><path d="M0 0"/></svg>"#,
        ),
        (
            "extension/icons/b.svg",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"><script/></svg>"#,
        ),
    ]);
    let mut extension = convert(&path, false).unwrap();
    assert_eq!(extension.id, "me.demo");
    assert_eq!(extension.icon_themes, ["Demo Icons"]);
    let icons = extension.icons[0].clone();
    assert_eq!(icons.icons.len(), 1);
    assert_eq!((icons.names.file, icons.light.file), (Some(0), Some(0)));
    assert_eq!((icons.names.folder, icons.names.folder_open), (None, None));
    assert_eq!(icons.names.extensions, [("ts".to_string(), 0)].into());
    assert!(icons.names.files.is_empty());
    assert_eq!(extension.name, "Demo Pack");
    assert_eq!(extension.themes.len(), 1);
    let theme = &extension.themes[0];
    assert_eq!(theme.colors["editor.background"], "#112233");
    assert_eq!(theme.colors["editor.foreground"], "#eeeeee");
    assert_eq!(theme.syntax["comment"], "#00ff00");
    assert_eq!(theme.syntax["string"], "#0000ff");
    assert_eq!(extension.snippets.len(), 1);
    assert_eq!(extension.snippets[0].languages, ["python"]);
    let left_out = extension.left_out.join("\n");
    for part in [
        "\"Gone\"",
        "\"Outside\"",
        "program",
        "plain shapes (1)",
        "shortcuts",
    ] {
        assert!(left_out.contains(part), "{part} in {left_out}");
    }

    // Kept, read back, and removed.
    let folder = dir.0.join("extensions");
    save(&folder, &extension).unwrap();
    std::fs::write(folder.join("vsix-bad.x.json"), "{").unwrap();
    std::fs::copy(
        folder.join("vsix-me.demo.json"),
        folder.join("vsix-me.other.json"),
    )
    .unwrap();
    let (list, problems) = load(&folder);
    assert_eq!(load_icons(&folder, "me.demo", 0).unwrap(), icons);
    assert!(load_icons(&folder, "me.demo", 1).is_err());
    assert!(load_icons(&folder, "../x", 0).is_err());
    // Another version without icons takes the old ones away.
    extension.icons.clear();
    assert_eq!(list, [extension.clone()]);
    save(&folder, &extension).unwrap();
    assert!(load_icons(&folder, "me.demo", 0).is_err());
    assert_eq!(problems.len(), 2);
    remove(&folder, "me.demo").unwrap();
    assert!(load(&folder).0.is_empty());
}

#[test]
fn the_picture_is_kept_small_and_goes_with_the_extension() {
    let dir = Dir::new();
    let folder = dir.0.join("extensions");
    let install = |icon: &str, bytes: &[u8]| {
        let manifest = format!(
            r#"{{ "name": "p", "publisher": "me", "icon": "{icon}", "contributes": {{
                 "snippets": [{{ "language": "c", "path": "s.json" }}] }} }}"#
        );
        let package = dir.package_of(&[
            ("extension/package.json", manifest.as_bytes()),
            (
                "extension/s.json",
                br#"{ "a": { "prefix": "a", "body": "a" } }"#,
            ),
            ("extension/img/i.png", bytes),
            ("outside.png", bytes),
        ]);
        install(&folder, &package, false).unwrap();
        load_picture(&folder, "me.p").unwrap()
    };
    let png = picture::tests::png(300, 300);
    let kept = install("./img/i.png", &png).unwrap();
    assert_eq!(kept.into_pixels().dimensions(), (128, 128));
    assert_eq!(load(&folder).0.len(), 1, "it is not taken for an extension");
    // A version whose picture can't be used is installed without, and the old one goes.
    for (icon, bytes) in [
        ("img/i.png", &b"no picture"[..]),
        ("img/i.png", &vec![7; picture::MAX_BYTES as usize + 1]),
        ("../outside.png", &png),
        ("img/none.png", &png),
    ] {
        assert!(install("img/i.png", &png).is_some());
        assert_eq!(install(icon, bytes), None, "{icon}");
    }
    install("img/i.png", &png);
    assert!(load_picture(&folder, "../x").is_err());
    remove(&folder, "me.p").unwrap();
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn an_extension_that_cannot_work_is_refused_with_the_reason() {
    let dir = Dir::new();
    let refused = |publisher: &str, name: &str| {
        let manifest =
            format!(r#"{{ "name": "{name}", "publisher": "{publisher}", "main": "x.js" }}"#);
        let path = dir.package(&[("extension/package.json", &manifest)]);
        format!("{:#}", convert(&path, false).unwrap_err())
    };
    assert!(refused("a", "b").contains("program written for VS Code"));
    assert!(refused("golang", "Go").contains("gopls"));
    assert!(refused("..", "x").contains("no valid name"));
    assert!(refused("a/b", "x").contains("no valid name"));

    std::fs::write(dir.0.join("test.vsix"), "not a zip").unwrap();
    assert!(convert(&dir.0.join("test.vsix"), false).is_err());
}

#[test]
fn a_file_that_unpacks_to_too_much_is_refused() {
    let dir = Dir::new();
    let huge = format!("{{\"colors\":{{}}}}{}", " ".repeat(9 * 1024 * 1024));
    let path = dir.package(&[
        ("extension/package.json", MANIFEST),
        ("extension/themes/dark.json", &huge),
        (
            "extension/snippets.json",
            r#"{ "Main": { "prefix": "main", "body": "x" } }"#,
        ),
    ]);
    assert!(std::fs::metadata(&path).unwrap().len() < 100_000);
    let extension = convert(&path, false).unwrap();
    assert!(extension.themes.is_empty());
    assert!(extension.left_out.iter().any(|p| p.contains("too large")));
}

#[test]
fn a_known_language_server_is_kept_without_the_program_around_it() {
    let dir = Dir::new();
    let folder = dir.0.join("extensions");
    let manifest =
        r#"{ "name": "vscode-yaml", "publisher": "RedHat", "main": "dist/extension.js" }"#;
    let server = "extension/dist/languageserver.js";
    let path = dir.package(&[
        ("extension/package.json", manifest),
        ("extension/dist/extension.js", "no"),
        (server, "yes"),
        ("extension/dist/l10n/a.json", "{}"),
    ]);
    let extension = install(&folder, &path, false).unwrap();
    assert!(extension.server);
    let kept = server_folder(&folder, "redhat.vscode-yaml").unwrap();
    assert!(kept.join("dist/languageserver.js").is_file());
    assert!(kept.join("dist/l10n/a.json").is_file());
    assert!(!kept.join("dist/extension.js").exists() && !kept.join("package.json").exists());
    assert!(load(&folder).0[0].server);

    // A bad package leaves the installed one alone, and nothing outside the folder.
    for bad in [
        "extension/dist/../../../evil.js",
        "extension/dist/nul",
        "extension/dist/a:b",
    ] {
        let path = dir.package(&[
            ("extension/package.json", manifest),
            (server, "new"),
            (bad, "x"),
        ]);
        assert!(install(&folder, &path, false).is_err(), "{bad}");
        assert_eq!(
            std::fs::read(kept.join("dist/languageserver.js")).unwrap(),
            b"yes"
        );
    }
    assert!(!dir.0.join("evil.js").exists());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);

    // Its files gone, the server is not offered.
    std::fs::remove_file(kept.join("dist/languageserver.js")).unwrap();
    assert!(!load(&folder).0[0].server);
    remove(&folder, "redhat.vscode-yaml").unwrap();
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn ids_never_become_other_paths() {
    let folder = Path::new("x");
    for id in ["a.b/../../c", "a", "..", "a.b\\c", "A.b", "a..b", "c:.x"] {
        assert_eq!(file_of(folder, id), None, "{id}");
        assert!(remove(folder, id).is_err());
    }
    assert!(
        file_of(folder, "con.x")
            .unwrap()
            .ends_with("vsix-con.x.json")
    );
}

#[test]
fn the_users_own_snippets_are_read_too() {
    let dir = Dir::new();
    // The files made for the user are valid, and have nothing in them yet.
    let python = ensure_user_snippets(&dir.0, Some("python")).unwrap();
    ensure_user_snippets(&dir.0, None).unwrap();
    assert!(ensure_user_snippets(&dir.0, Some("../x")).is_err());
    assert_eq!(load_user_snippets(&dir.0), (Vec::new(), Vec::new()));
    let text = std::fs::read_to_string(&python)
        .unwrap()
        .replace("    // ", "");
    let example = text[text.find("\"Print").unwrap()..].to_string();
    std::fs::write(&python, format!("{{{example}")).unwrap();
    std::fs::write(dir.0.join("bad.json"), "{").unwrap();
    // Never written over.
    ensure_user_snippets(&dir.0, Some("python")).unwrap();
    let (snippets, problems) = load_user_snippets(&dir.0);
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].languages, ["python"]);
    assert_eq!(snippets[0].body, "print(\"$1\")\n$0");
    assert_eq!(problems.len(), 1);
}

/// Real packages, if a folder of them is named: `KNURL_TEST_VSIX=dir`.
#[test]
fn real_packages_convert() {
    let Some(dir) = std::env::var_os("KNURL_TEST_VSIX") else {
        return;
    };
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match convert(&path, false) {
            Ok(e) => {
                println!(
                    "{} {}: {} snippets, not: {:?}",
                    e.name,
                    e.version,
                    e.snippets.len(),
                    e.left_out
                );
                for theme in &e.themes {
                    println!(
                        "  {} {:?} {} colors {:?}",
                        theme.name,
                        theme.appearance,
                        theme.colors.len(),
                        theme.syntax
                    );
                }
            }
            Err(err) => println!("{}: {err:#}", path.display()),
        }
    }
}
