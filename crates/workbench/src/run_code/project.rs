//! Running the project a file belongs to: Flutter and Android apps, Gradle and Maven,
//! .NET, Go, Cargo, Swift and Dart packages, CMake, Zig, and web apps with npm scripts.
//!
//! A project is recognized by its own files (pubspec.yaml, build.gradle...) between the
//! file and the open folder; folders above that are never looked at, since trust was
//! given to the open folder only. Project files are data here: they are read with a
//! size limit, and a name taken from one is checked before it becomes an argument.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::tools::{Tool, Tools};
use super::{Plan, Target, output_path, parent};

/// Project files larger than this are not read.
const MAX_PROJECT_FILE: u64 = 1024 * 1024;
/// Folders looked through for a project file.
const MAX_DEPTH: usize = 64;
/// Entries of one folder looked at.
const MAX_ENTRIES: usize = 4096;

type Found = Option<Result<Plan, String>>;

/// How to run `target` as part of its project. `None` when it is not in a project this
/// knows (the file is then run on its own); an error when it is, but cannot be run.
pub(super) fn plan(language: &str, target: &Target, tools: &Tools) -> Found {
    // A selection is run on its own.
    if target.file != target.source {
        return None;
    }
    let near = Near::new(target);
    match language {
        "dart" => flutter(&near, tools).or_else(|| dart(&near, tools)),
        // The native side of a Flutter app is run with the app.
        "kotlin" | "java" => flutter(&near, tools)
            .or_else(|| gradle(&near, tools))
            .or_else(|| maven(&near, tools)),
        "scala" => gradle(&near, tools).or_else(|| maven(&near, tools)),
        "swift" => flutter(&near, tools).or_else(|| swift(&near, tools)),
        "csharp" | "fsharp" | "vb" => dotnet(&near, tools),
        "go" => go(&near, tools),
        "rust" => cargo(&near, tools),
        "zig" => zig(&near, tools),
        "c" | "cpp" => cmake(&near, target, tools),
        "javascript" | "typescript" => {
            web(&near, tools, false).or_else(|| typescript_runner(language, &near, tools))
        }
        "javascriptreact" | "typescriptreact" | "vue" | "svelte" | "astro" => {
            web(&near, tools, true)
        }
        _ => None,
    }
}

/// The file and the folders its project may be in, nearest first.
struct Near<'a> {
    file: &'a Path,
    folders: Vec<&'a Path>,
}

impl<'a> Near<'a> {
    fn new(target: &Target<'a>) -> Self {
        let file = target.source;
        let dir = parent(file);
        let folders = match target.workspace.filter(|w| dir.starts_with(w)) {
            Some(workspace) => dir
                .ancestors()
                .take_while(|d| d.starts_with(workspace))
                .take(MAX_DEPTH)
                .collect(),
            None => vec![dir],
        };
        Self { file, folders }
    }

    /// The nearest folder holding `name`.
    fn with(&self, name: &str) -> Option<&'a Path> {
        self.folders.iter().copied().find(|d| d.join(name).exists())
    }

    /// The file's path below `root`, with forward slashes.
    fn below(&self, root: &Path) -> String {
        self.file
            .strip_prefix(root)
            .unwrap_or(self.file)
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A project file's text; `None` when it is missing, unreadable or too large.
fn read(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_PROJECT_FILE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_PROJECT_FILE).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// The files directly in `dir`, by name.
pub(super) fn files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .take(MAX_ENTRIES)
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

fn one(step: (PathBuf, Vec<String>), cwd: &Path) -> Plan {
    Plan {
        steps: vec![step],
        cwd: cwd.to_path_buf(),
    }
}

/// Whether Dart code declares a top-level `main`.
fn has_dart_main(code: &str) -> bool {
    code.lines().any(|line| {
        !line.starts_with([' ', '\t', '/', '*'])
            && (line.starts_with("main(") || line.contains(" main("))
    })
}

fn flutter(near: &Near, tools: &Tools) -> Found {
    let root = near.with("pubspec.yaml")?;
    let pubspec = read(&root.join("pubspec.yaml"))?;
    if !pubspec.lines().any(|l| l.trim() == "sdk: flutter") {
        return None;
    }
    let file = near.below(root);
    let folder = file.split('/').next().unwrap_or_default();
    // Command-line tools beside the app are plain Dart.
    if file.ends_with(".dart") && matches!(folder, "bin" | "tool") {
        return None;
    }
    Some(tools.flutter().and_then(|flutter| {
        let args = if file.ends_with("_test.dart") {
            vec!["test".to_string(), file]
        } else if file.ends_with(".dart")
            && file != "lib/main.dart"
            && read(near.file).is_some_and(|code| has_dart_main(&code))
        {
            vec!["run".into(), "-t".into(), file]
        } else if root.join("lib").join("main.dart").is_file() {
            vec!["run".into()]
        } else {
            return Err(
                "This Flutter project has no lib/main.dart: open the file with main() and run \
                 that one."
                    .into(),
            );
        };
        Ok(one(flutter.step(args), root))
    }))
}

fn dart(near: &Near, tools: &Tools) -> Found {
    let root = near.with("pubspec.yaml")?;
    let dart = tools.dart()?;
    let file = near.below(root);
    let args = if file.ends_with("_test.dart") {
        ["test".to_string(), file]
    } else {
        ["run".into(), file]
    };
    Some(Ok(one((dart, args.into()), root)))
}

const GRADLE_FILES: [&str; 2] = ["build.gradle.kts", "build.gradle"];

/// A Gradle build script without its `//` comments.
fn build_script(dir: &Path) -> Option<String> {
    let script = GRADLE_FILES.iter().find_map(|name| read(&dir.join(name)))?;
    let mut code = String::with_capacity(script.len());
    for line in script.lines() {
        // Not the "//" of an address in a string.
        let end = line
            .match_indices("//")
            .find(|(i, _)| *i == 0 || !line[..*i].ends_with(':'))
            .map_or(line.len(), |(i, _)| i);
        code.push_str(&line[..end]);
        code.push('\n');
    }
    Some(code)
}

fn is_android_app(script: &str) -> bool {
    script.contains("com.android.application") || script.contains("plugins.android.application")
}

/// Whether a build script applies Gradle's own `application` plugin.
fn is_jvm_app(script: &str) -> bool {
    script.contains("mainClass")
        || script.lines().any(|line| {
            let line: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            matches!(
                line.as_str(),
                "application"
                    | "`application`"
                    | "id'application'"
                    | "id\"application\""
                    | "id(\"application\")"
                    | "id('application')"
                    | "applyplugin:'application'"
                    | "applyplugin:\"application\""
            )
        })
}

fn gradle(near: &Near, tools: &Tools) -> Found {
    let module = near
        .folders
        .iter()
        .copied()
        .find(|d| GRADLE_FILES.iter().any(|f| d.join(f).is_file()))?;
    // The build's root: where the settings (or the wrapper) are.
    let root = near
        .folders
        .iter()
        .copied()
        .find(|d| {
            d.join("settings.gradle.kts").is_file()
                || d.join("settings.gradle").is_file()
                || d.join("gradle/wrapper/gradle-wrapper.jar").is_file()
        })
        .unwrap_or(module);
    let script = build_script(module)?;
    // In a library of an Android app, the app is what runs.
    let app = root.join("app");
    let (module, script) = if is_android_app(&script) || !script.contains("com.android.library") {
        (module.to_path_buf(), script)
    } else {
        let script = build_script(&app)?;
        (app, script)
    };
    let android = is_android_app(&script);
    let in_tests = near.below(&module).starts_with("src/test/");
    let task = if android && in_tests {
        "testDebugUnitTest"
    } else if in_tests {
        "test"
    } else if android {
        "installDebug"
    } else if script.contains("org.springframework.boot") {
        "bootRun"
    } else if is_jvm_app(&script) {
        "run"
    } else {
        return None;
    };
    Some(gradle_plan(root, &module, &script, task, android, tools))
}

fn gradle_plan(
    root: &Path,
    module: &Path,
    script: &str,
    task: &str,
    android: bool,
    tools: &Tools,
) -> Result<Plan, String> {
    let mut path = String::from(":");
    for part in module.strip_prefix(root).unwrap_or(Path::new("")) {
        let part = part.to_string_lossy();
        if !part
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(format!(
                "\"{part}\" cannot be used as a Gradle project name."
            ));
        }
        path.push_str(&part);
        path.push(':');
    }
    path.push_str(task);
    let gradle = tools.gradle(root, android)?;
    let mut steps = vec![gradle.step([path.as_str(), "--console=plain"])];
    if android && task == "installDebug" {
        // Checked before the build, which can take minutes.
        let adb = tools.adb()?;
        if let Some(id) = android_app_id(script) {
            // `adb shell` joins its arguments into a command line on the device: `id`
            // holds only letters, digits, dots and underscores.
            let args = [
                "shell",
                "monkey",
                "-p",
                id.as_str(),
                "-c",
                "android.intent.category.LAUNCHER",
                "1",
            ];
            steps.push((adb, args.map(String::from).to_vec()));
        }
    }
    Ok(Plan {
        steps,
        cwd: root.to_path_buf(),
    })
}

/// The text a build script gives `name`: `name "x"`, `name = 'x'`, `name("x")`.
fn script_string<'a>(script: &'a str, name: &str) -> Option<&'a str> {
    script.match_indices(name).find_map(|(at, _)| {
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
        if script[..at].ends_with(word) {
            return None;
        }
        let rest = script[at + name.len()..]
            .trim_start_matches([' ', '\t'])
            .trim_start_matches(['=', '('])
            .trim_start_matches([' ', '\t']);
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value = &rest[1..];
        value.find(quote).map(|end| &value[..end])
    })
}

/// The installed name of the app's debug build, if the build script says it plainly.
fn android_app_id(script: &str) -> Option<String> {
    let mut id = script_string(script, "applicationId")
        .or_else(|| script_string(script, "namespace"))?
        .to_string();
    if let Some(suffix) = debug_block(script).and_then(|b| script_string(b, "applicationIdSuffix"))
    {
        if !suffix.starts_with('.') {
            id.push('.');
        }
        id.push_str(suffix);
    }
    let valid = id.contains('.')
        && id.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphabetic())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    valid.then_some(id)
}

/// What the `debug { ... }` build type holds.
fn debug_block(script: &str) -> Option<&str> {
    let start = ["debug {", "debug{", "(\"debug\") {", "(\"debug\"){"]
        .iter()
        .find_map(|open| Some(script.find(open)? + open.len()))?;
    let mut depth = 1usize;
    for (i, c) in script[start..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(&script[start..start + i]);
        }
    }
    None
}

fn maven(near: &Near, tools: &Tools) -> Found {
    let root = near.with("pom.xml")?;
    let pom = read(&root.join("pom.xml"))?;
    let goals: &[&str] = if near.below(root).starts_with("src/test/") {
        &["test"]
    } else if pom.contains("spring-boot-maven-plugin") {
        &["spring-boot:run"]
    } else if pom.contains("exec-maven-plugin") {
        &["compile", "exec:java"]
    } else {
        return None;
    };
    let goals = goals.iter().copied();
    Some(
        tools
            .maven(root)
            .map(|maven| one(maven.step(["--batch-mode"].into_iter().chain(goals)), root)),
    )
}

fn dotnet(near: &Near, tools: &Tools) -> Found {
    let (root, project) = near.folders.iter().find_map(|dir| {
        let mut projects = files_in(dir).into_iter().filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "csproj" | "fsproj" | "vbproj"))
        });
        let first = projects.next()?;
        // Two projects in one folder: there is no telling which one is meant.
        projects.next().is_none().then_some((*dir, first))
    })?;
    let dotnet = tools.program("dotnet")?;
    let tests = read(&project)?.contains("Microsoft.NET.Test.Sdk");
    let args = if tests {
        vec!["test".to_string(), text(&project)]
    } else {
        vec!["run".into(), "--project".into(), text(&project)]
    };
    Some(Ok(one((dotnet, args), root)))
}

fn go(near: &Near, tools: &Tools) -> Found {
    near.with("go.mod")?;
    let go = tools.program("go")?;
    let dir = parent(near.file);
    let code = read(near.file)?;
    let args: &[&str] = if near.below(dir).ends_with("_test.go") {
        &["test", "-v", "."]
    } else if code
        .lines()
        .any(|l| l.split_whitespace().take(2).eq(["package", "main"]))
    {
        // The whole package: main may use the folder's other files.
        &["run", "."]
    } else {
        return None;
    };
    let args = args.iter().map(|a| a.to_string()).collect();
    Some(Ok(one((go, args), dir)))
}

/// A file of a Cargo package may use other crates; only a file on its own is compiled
/// with rustc.
fn cargo(near: &Near, tools: &Tools) -> Found {
    let package = near.with("Cargo.toml")?;
    let cargo = tools.program("cargo")?;
    let file = near.below(package);
    let stem = near.file.file_stem()?.to_string_lossy().into_owned();
    let mut args = vec!["run".to_string()];
    // src/bin/NAME.rs is the binary NAME, examples/NAME.rs the example NAME and
    // tests/NAME.rs the test NAME.
    match file.split('/').collect::<Vec<_>>()[..] {
        ["src", "bin", _] => args.extend(["--bin".into(), stem]),
        ["examples", _] => args.extend(["--example".into(), stem]),
        ["tests", _] => args = vec!["test".into(), "--test".into(), stem],
        _ => {}
    }
    args.push("--manifest-path".into());
    args.push(text(&package.join("Cargo.toml")));
    Some(Ok(one((cargo, args), package)))
}

fn swift(near: &Near, tools: &Tools) -> Found {
    let root = near.with("Package.swift")?;
    let swift = tools.program("swift")?;
    let verb = if near.below(root).starts_with("Tests/") {
        "test"
    } else {
        "run"
    };
    Some(Ok(one((swift, vec![verb.into()]), root)))
}

fn zig(near: &Near, tools: &Tools) -> Found {
    let root = near.with("build.zig")?;
    if !read(&root.join("build.zig"))?.contains("step(\"run\"") {
        return None;
    }
    let zig = tools.program("zig")?;
    Some(Ok(one((zig, vec!["build".into(), "run".into()]), root)))
}

/// `cmake` commands named `command` in a CMakeLists.txt: the words of each.
fn cmake_calls(code: &str, command: &str) -> Vec<Vec<String>> {
    let mut plain = String::with_capacity(code.len());
    for line in code.lines() {
        plain.push_str(line.split('#').next().unwrap_or_default());
        plain.push('\n');
    }
    plain
        .match_indices(command)
        .filter(|(at, _)| !plain[..*at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
        .filter_map(|(at, _)| {
            let rest = plain[at + command.len()..].trim_start().strip_prefix('(')?;
            let words = rest[..rest.find(')')?]
                .split_whitespace()
                .map(|w| w.trim_matches('"').to_string())
                .collect::<Vec<_>>();
            (!words.is_empty()).then_some(words)
        })
        .collect()
}

/// The program of a CMakeLists.txt to run for `file`: the one listing the file, else
/// the first.
fn cmake_target(code: &str, project: Option<&str>, file: &str) -> Option<String> {
    let calls: Vec<Vec<String>> = cmake_calls(code, "add_executable")
        .into_iter()
        .filter(|w| !matches!(w.get(1).map(String::as_str), Some("IMPORTED" | "ALIAS")))
        .collect();
    let lists_file = |words: &&Vec<String>| {
        words[1..]
            .iter()
            .any(|w| w == file || w.rsplit('/').next() == Some(file))
    };
    let words = calls.iter().find(lists_file).or(calls.first())?;
    let name = match words[0].as_str() {
        "${PROJECT_NAME}" | "${CMAKE_PROJECT_NAME}" => project?.to_string(),
        name => name.to_string(),
    };
    let plain = !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'));
    plain.then_some(name)
}

fn cmake(near: &Near, target: &Target, tools: &Tools) -> Found {
    let lists = |dir: &Path| read(&dir.join("CMakeLists.txt"));
    let (code, _) = near.folders.iter().find_map(|dir| {
        let code = lists(dir)?;
        code.contains("add_executable").then_some((code, dir))
    })?;
    // The outermost project() is the one to configure.
    let (root, project) = near.folders.iter().rev().find_map(|dir| {
        let name = cmake_calls(&lists(dir)?, "project").first()?[0].clone();
        Some((*dir, name))
    })?;
    let cmake = tools.program("cmake")?;
    let file = near.file.file_name()?.to_string_lossy().into_owned();
    let name = cmake_target(&code, Some(&project), &file)?;
    // Built in Knurl's own folder, one per project.
    let build = output_path(parent(target.output), &root.join("CMakeLists.txt")).with_extension("");
    let bin = build.join("bin");
    let mut configure = vec!["-S".to_string(), text(root), "-B".into(), text(&build)];
    // Visual Studio and Xcode add a folder per configuration unless told otherwise.
    for config in ["", "_DEBUG", "_RELEASE"] {
        configure.push(format!(
            "-DCMAKE_RUNTIME_OUTPUT_DIRECTORY{config}={}",
            text(&bin)
        ));
    }
    let make = [
        "--build",
        &text(&build),
        "--config",
        "Debug",
        "--target",
        &name,
    ]
    .map(String::from)
    .to_vec();
    let program = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    Some(Ok(Plan {
        steps: vec![
            (cmake.clone(), configure),
            (cmake, make),
            (program, Vec::new()),
        ],
        cwd: root.to_path_buf(),
    }))
}

/// A web or React Native app: its npm script. `component` files (.tsx, .vue...) cannot
/// run on their own, so for them a missing script is an error.
fn web(near: &Near, tools: &Tools, component: bool) -> Found {
    let cannot =
        |why: &str| component.then(|| Err(format!("This file runs as part of an app, and {why}")));
    let Some(root) = near.with("package.json") else {
        return cannot("no package.json was found for it.");
    };
    let Some(package) =
        read(&root.join("package.json")).and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return cannot("its package.json could not be read.");
    };
    let depends = |name: &str| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|list| package[*list].get(name).is_some())
    };
    let native: &[&str] = if depends("expo") {
        &["start"]
    } else if depends("react-native") {
        if cfg!(target_os = "macos") && near.below(root).starts_with("ios/") {
            &["ios"]
        } else {
            &["android", "ios", "start"]
        }
    } else if component {
        &["dev", "start", "serve"]
    } else {
        // A plain script: Node runs it.
        return None;
    };
    let Some(script) = native
        .iter()
        .find(|s| package["scripts"].get(**s).is_some_and(Value::is_string))
    else {
        return cannot("its package.json has no \"dev\" or \"start\" script.");
    };
    if near.with("node_modules").is_none() && near.with(".pnp.cjs").is_none() {
        return Some(Err(
            "The project's packages are not installed yet: run \"npm install\" in a terminal, \
             then try again."
                .into(),
        ));
    }
    Some(
        tools
            .npm()
            .map(|npm: Tool| one(npm.step(["run", script]), root)),
    )
}

/// The project's own `tsx`, which runs all of TypeScript; Node alone runs only what it
/// can turn into JavaScript by leaving types out.
fn typescript_runner(language: &str, near: &Near, tools: &Tools) -> Found {
    if language != "typescript" {
        return None;
    }
    const TSX: &str = "node_modules/tsx/dist/cli.mjs";
    let root = near.with(TSX)?;
    let args = vec![text(&root.join(TSX)), text(near.file)];
    Some(Ok(one((tools.node()?, args), parent(near.file))))
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
