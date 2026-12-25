//! The tasks a project has by itself, from the project files at the top of the folder.
//! Nothing is run to find them.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::Value;

use crate::{Group, Kind, Task, Word};

/// Largest project file read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Most scripts or targets listed from one file.
const MAX_LISTED: usize = 100;
/// Most names looked at in the folder.
const MAX_NAMES: usize = 5000;

/// The tasks found for `folder`. Reads the disk.
pub fn detect(folder: &Path) -> Vec<Task> {
    let names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .take(MAX_NAMES)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let has = |name: &str| names.iter().any(|n| n == name);
    let read = |name: &str| has(name).then(|| read(&folder.join(name))).flatten();
    let mut tasks = Vec::new();
    let mut add = |source: &'static str, name: &str, group: Option<Group>, words: &[&str]| {
        let mut words = words.iter().map(|w| Word::literal(*w));
        let mut task = Task::new(format!("{source}: {name}"), Kind::Process);
        task.source = Some(source);
        task.command = words.next();
        task.args = words.collect();
        task.group = group;
        tasks.push(task);
    };
    let (build, test) = (Some(Group::Build), Some(Group::Test));

    if has("Cargo.toml") {
        add("cargo", "build", build, &["cargo", "build"]);
        add("cargo", "test", test, &["cargo", "test"]);
        add("cargo", "check", build, &["cargo", "check"]);
        add("cargo", "clippy", build, &["cargo", "clippy"]);
        add("cargo", "run", None, &["cargo", "run"]);
    }
    if let Some(text) = read("package.json") {
        let manager = [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
        ]
        .into_iter()
        .find_map(|(lock, manager)| has(lock).then_some(manager))
        .unwrap_or("npm");
        for script in scripts(&text) {
            let group = match script.split(':').next() {
                Some("build" | "compile") => build,
                Some("test") => test,
                _ => None,
            };
            add(manager, &script, group, &[manager, "run", &script]);
        }
    }
    if has("tsconfig.json") {
        let compiler = folder.join("node_modules").join(".bin");
        if compiler.join("tsc").is_file() || compiler.join("tsc.cmd").is_file() {
            let words = ["./node_modules/.bin/tsc", "-p", "tsconfig.json"];
            add("tsc", "build - tsconfig.json", build, &words);
        }
    }
    if has("go.mod") {
        add("go", "build", build, &["go", "build", "./..."]);
        add("go", "test", test, &["go", "test", "./..."]);
    }
    if names.iter().any(|n| {
        [".sln", ".slnx", ".csproj", ".fsproj", ".vbproj"]
            .iter()
            .any(|e| n.ends_with(e))
    }) {
        add("dotnet", "build", build, &["dotnet", "build"]);
        add("dotnet", "test", test, &["dotnet", "test"]);
    }
    if has("build.gradle") || has("build.gradle.kts") {
        let gradle = if has("gradlew") || has("gradlew.bat") {
            "./gradlew"
        } else {
            "gradle"
        };
        add("gradle", "build", build, &[gradle, "build"]);
        add("gradle", "test", test, &[gradle, "test"]);
    }
    if has("pom.xml") {
        let maven = if has("mvnw") || has("mvnw.cmd") {
            "./mvnw"
        } else {
            "mvn"
        };
        add("maven", "package", build, &[maven, "package"]);
        add("maven", "test", test, &[maven, "test"]);
    }
    if let Some(text) = read("pubspec.yaml") {
        let tool = if text.contains("sdk: flutter") {
            "flutter"
        } else {
            "dart"
        };
        add(tool, "pub get", None, &[tool, "pub", "get"]);
        add(tool, "test", test, &[tool, "test"]);
        if tool == "flutter" {
            add(tool, "build apk", build, &[tool, "build", "apk"]);
            add(tool, "build web", build, &[tool, "build", "web"]);
        }
    }
    if has("CMakeLists.txt") && folder.join("build").join("CMakeCache.txt").is_file() {
        add("cmake", "build", build, &["cmake", "--build", "build"]);
    }
    if let Some(text) = ["GNUmakefile", "makefile", "Makefile"]
        .iter()
        .find_map(|name| read(name))
    {
        add("make", "default", build, &["make"]);
        for target in make_targets(&text) {
            let group = match target.as_str() {
                "all" | "build" => build,
                "test" | "check" => test,
                _ => None,
            };
            add("make", &target, group, &["make", &target]);
        }
    }
    tasks
}

/// A project file's text, if it is a readable size and UTF-8.
fn read(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAX_FILE_BYTES).then_some(text)
}

/// The names of package.json's scripts, in the file's order as far as it is kept.
fn scripts(text: &str) -> Vec<String> {
    let Ok(root) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let Some(scripts) = root.get("scripts").and_then(Value::as_object) else {
        return Vec::new();
    };
    scripts
        .iter()
        // One that looks like an option would be taken for one.
        .filter(|(name, value)| value.is_string() && !name.starts_with('-') && clean(name))
        .map(|(name, _)| name.clone())
        .take(MAX_LISTED)
        .collect()
}

/// The targets a makefile names plainly: not patterns, variables or special ones.
fn make_targets(text: &str) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((names, rest)) = line.split_once(':') else {
            continue;
        };
        // `NAME := value` and `NAME ::= value` set variables.
        if line.starts_with([' ', '\t', '#', '.', '-'])
            || rest.trim_start_matches(':').starts_with('=')
            || names.contains('=')
        {
            continue;
        }
        for name in names.split_whitespace() {
            let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
            if name.starts_with('-')
                || !name.chars().all(plain)
                || targets.iter().any(|t| t == name)
            {
                continue;
            }
            targets.push(name.to_owned());
            if targets.len() == MAX_LISTED {
                return targets;
            }
        }
    }
    targets
}

fn clean(name: &str) -> bool {
    !name.is_empty() && !name.contains(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tasks-detect-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for (file, text) in files {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Self(dir)
        }

        fn commands(&self) -> Vec<(String, String)> {
            detect(&self.0)
                .into_iter()
                .map(|t| (t.label.clone(), t.command_text()))
                .collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn projects_have_their_usual_tasks() {
        let folder = Folder::new(
            "usual",
            &[
                ("Cargo.toml", ""),
                (
                    "package.json",
                    r#"{"scripts": {"build": "x", "test:unit": "x", "--bad": "x", "n": 1}}"#,
                ),
                ("pnpm-lock.yaml", ""),
                ("build.gradle.kts", ""),
                ("gradlew", ""),
                ("App.csproj", ""),
            ],
        );
        let tasks = detect(&folder.0);
        let find = |label: &str| tasks.iter().find(|t| t.label == label).unwrap();
        assert_eq!(find("cargo: build").group, Some(Group::Build));
        assert_eq!(find("pnpm: build").command_text(), "pnpm run build");
        assert_eq!(find("pnpm: test:unit").group, Some(Group::Test));
        assert_eq!(find("gradle: test").command_text(), "./gradlew test");
        assert_eq!(find("dotnet: build").command_text(), "dotnet build");
        assert!(!tasks.iter().any(|t| t.label.contains("bad")));
        assert!(tasks.iter().all(|t| t.args.iter().all(|a| a.literal)));
        assert!(!tasks.iter().any(|t| t.is_default));
    }

    #[test]
    fn makefile_targets_are_the_plain_ones() {
        let folder = Folder::new(
            "make",
            &[(
                "Makefile",
                "CC := gcc\nX ::= 1\n.PHONY: all clean\nall: main.o lib\n\tgcc: x\n%.o: %.c\n$(OUT): y\nclean:\nall: more\nhttp = a://b\n",
            )],
        );
        assert_eq!(
            folder.commands(),
            [
                ("make: default".to_owned(), "make".to_owned()),
                ("make: all".to_owned(), "make all".to_owned()),
                ("make: clean".to_owned(), "make clean".to_owned()),
            ]
        );
    }

    #[test]
    fn odd_files_give_nothing() {
        let folder = Folder::new("odd", &[("package.json", "{nope"), ("notes.txt", "")]);
        assert!(folder.commands().is_empty());
        assert!(detect(&folder.0.join("missing")).is_empty());
    }
}
