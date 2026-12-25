//! Run Code (Ctrl+Alt+N): runs the active file, or the selected code, in a terminal,
//! the way a "code runner" does.
//!
//! This module only decides *what* to run: the project the file belongs to
//! ([`project`]: a Flutter or Android app, a Cargo package...), or else the steps for
//! the file's language (compile, then run, for C, C++ and Rust), with every program
//! found on PATH and every variable filled in. Each step is an argument list, never a shell command line, and the steps
//! run one after another in one terminal through `knurl-run` (crates/run-helper).
//!
//! Languages are chosen by file extension and named with VS Code's language ids, which
//! also key the user's own `runCode.executorMap` (a ".ext" key works too):
//!
//! ```jsonc
//! "runCode.executorMap": {
//!     "python": ["python3", "-X", "utf8", "${file}"],
//!     "c": [["clang", "${file}", "-O2", "-o", "${output}"], ["${output}"]]
//! }
//! ```

mod project;
mod tools;

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub(crate) use tools::Tools;

/// The user's executors, by language id or ".ext".
pub(crate) const EXECUTOR_MAP: &str = "runCode.executorMap";
/// Whether to save the file first (default true): what runs is what is on disk.
pub(crate) const SAVE_FIRST: &str = "runCode.saveFileBeforeRun";
/// "fileDirectory" (default) or "workspaceFolder": where the program starts.
pub(crate) const CWD: &str = "runCode.cwd";

const MAX_STEPS: usize = 8;
const MAX_WORDS: usize = 64;
const MAX_WORD_LEN: usize = 4096;

/// What to run, ready for `knurl-run`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Each step: an absolute program path and its arguments.
    pub steps: Vec<(PathBuf, Vec<String>)>,
    pub cwd: PathBuf,
}

/// Where the file being run lives, and what to call things.
pub(crate) struct Target<'a> {
    /// The file to run: the active file, or a copy of the selection.
    pub file: &'a Path,
    /// The active file (its folder is the default working folder).
    pub source: &'a Path,
    pub workspace: Option<&'a Path>,
    /// Where compiled programs go (Knurl's own folder, not the project's).
    pub output: &'a Path,
}

/// VS Code's language id for a file Run Code may run: from the user's
/// `files.associations`, or its extension.
pub(crate) fn language_id(path: &Path) -> Option<&'static str> {
    if let Some(language) = syntax::associated_language(path) {
        return lsp::registry::language_id(language.name)
            .filter(|id| *id == "kotlin" || !defaults(id).is_empty());
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "py" | "pyw" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "go" => "go",
        "rs" => "rust",
        "c" => "c",
        "cc" | "cpp" | "cxx" | "c++" => "cpp",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "scala" | "sc" => "scala",
        "vb" => "vb",
        "cs" => "csharp",
        "fsx" => "fsharp",
        "rb" => "ruby",
        "php" => "php",
        "pl" => "perl",
        "lua" => "lua",
        "r" => "r",
        "dart" => "dart",
        "swift" => "swift",
        "jl" => "julia",
        "hs" => "haskell",
        "exs" => "elixir",
        "zig" => "zig",
        "groovy" => "groovy",
        "ml" => "ocaml",
        "sh" | "bash" => "shellscript",
        "ps1" => "powershell",
        "nim" => "nim",
        "cr" => "crystal",
        "d" => "d",
        "f90" | "f95" | "f03" | "f08" => "fortran",
        "erl" => "erlang",
        "clj" => "clojure",
        "lisp" => "lisp",
        "rkt" => "racket",
        "tcl" => "tcl",
        _ => return None,
    })
}

/// Built-in ways to run each language: alternatives tried in order (the first whose
/// programs are all installed wins), each a list of steps.
fn defaults(language: &str) -> &'static [&'static [&'static [&'static str]]] {
    const FILE: &str = "${file}";
    const OUT: &str = "${output}";
    match language {
        "python" if cfg!(windows) => &[&[&["python", "-u", FILE]], &[&["py", "-u", FILE]]],
        "python" => &[&[&["python3", "-u", FILE]], &[&["python", "-u", FILE]]],
        "javascript" => &[
            &[&["node", FILE]],
            &[&["bun", FILE]],
            &[&["deno", "run", FILE]],
        ],
        // Node runs TypeScript itself since 22.18 / 23.6.
        "typescript" => &[
            &[&["node", FILE]],
            &[&["bun", FILE]],
            &[&["deno", "run", FILE]],
        ],
        "go" => &[&[&["go", "run", FILE]]],
        "rust" => &[&[&["rustc", FILE, "-o", OUT], &[OUT]]],
        "c" => &[
            &[&["gcc", FILE, "-o", OUT], &[OUT]],
            &[&["clang", FILE, "-o", OUT], &[OUT]],
        ],
        "cpp" => &[
            &[&["g++", FILE, "-o", OUT], &[OUT]],
            &[&["clang++", FILE, "-o", OUT], &[OUT]],
        ],
        // Single-file programs: Java 11+, .NET 10+.
        "java" => &[&[&["java", FILE]]],
        "csharp" => &[&[&["dotnet", "run", FILE]]],
        "fsharp" => &[&[&["dotnet", "fsi", FILE]]],
        "ruby" => &[&[&["ruby", FILE]]],
        "php" => &[&[&["php", FILE]]],
        "perl" => &[&[&["perl", FILE]]],
        "lua" => &[&[&["lua", FILE]]],
        "r" => &[&[&["Rscript", FILE]]],
        "dart" => &[&[&["dart", "run", FILE]]],
        "swift" => &[&[&["swift", FILE]]],
        "julia" => &[&[&["julia", FILE]]],
        "haskell" => &[&[&["runghc", FILE]]],
        "elixir" => &[&[&["elixir", FILE]]],
        "zig" => &[&[&["zig", "run", FILE]]],
        "groovy" => &[&[&["groovy", FILE]]],
        "ocaml" => &[&[&["ocaml", FILE]]],
        "scala" => &[&[&["scala", FILE]]],
        "nim" => &[&[&["nim", "r", FILE]]],
        "crystal" => &[&[&["crystal", "run", FILE]]],
        "d" => &[&[&["rdmd", FILE]]],
        "fortran" => &[&[&["gfortran", FILE, "-o", OUT], &[OUT]]],
        "erlang" => &[&[&["escript", FILE]]],
        "clojure" => &[&[&["clojure", "-M", FILE]], &[&["bb", FILE]]],
        "lisp" => &[&[&["sbcl", "--script", FILE]]],
        "racket" => &[&[&["racket", FILE]]],
        "tcl" => &[&[&["tclsh", FILE]]],
        "shellscript" => &[&[&["bash", FILE]], &[&["sh", FILE]]],
        "powershell" => &[
            &[&["pwsh", "-NoProfile", "-File", FILE]],
            &[&["powershell", "-NoProfile", "-File", FILE]],
        ],
        _ => &[],
    }
}

/// The file's run steps, or why it cannot be run.
pub(crate) fn plan(
    target: &Target,
    settings: &Map<String, Value>,
    tools: &Tools,
) -> Result<Plan, String> {
    let find = |name: &str| tools.program(name);
    let language = language_id(target.file);
    let cwd = match settings.get(CWD).and_then(Value::as_str) {
        Some("workspaceFolder") => target.workspace.unwrap_or(parent(target.source)),
        _ => parent(target.source),
    }
    .to_path_buf();
    let vars = Vars::new(target);

    if let Some(user) = user_executor(target.file, language, settings)? {
        let steps = resolve(&user, &vars, &find).map_err(|missing| {
            format!("{missing} was not found. Install it, or change it in {EXECUTOR_MAP}.")
        })?;
        return Ok(Plan { steps, cwd });
    }

    let Some(language) = language else {
        return Err(format!(
            "Run Code does not know how to run {}. Add a way to run it in {EXECUTOR_MAP}.",
            display_name(target.file)
        ));
    };
    if let Some(plan) = project::plan(language, target, tools) {
        return plan;
    }
    match language {
        "python" => {
            if let Some(python) = virtual_environment(target.workspace) {
                let args = vec!["-u".into(), target.file.to_string_lossy().into_owned()];
                return Ok(Plan {
                    steps: vec![(python, args)],
                    cwd,
                });
            }
        }
        "kotlin" => {
            return kotlin_file(target, tools).map(|steps| Plan { steps, cwd });
        }
        _ => {}
    }
    let alternatives = defaults(language);
    let mut first_missing = None;
    for steps in alternatives {
        let steps: Vec<Vec<String>> = steps
            .iter()
            .map(|s| s.iter().map(|w| w.to_string()).collect())
            .collect();
        match resolve(&steps, &vars, &find) {
            Ok(steps) => return Ok(Plan { steps, cwd }),
            Err(missing) => {
                first_missing.get_or_insert(missing);
            }
        }
    }
    Err(match first_missing {
        Some(missing) => format!(
            "{missing} was not found, so {} cannot be run. Install it (and put it on PATH), \
             or choose another program in {EXECUTOR_MAP}.",
            display_name(target.file)
        ),
        None => format!(
            "Run Code does not know how to run {language} files. Add a way in {EXECUTOR_MAP}."
        ),
    })
}

/// The Python of the workspace's virtual environment.
fn virtual_environment(workspace: Option<&Path>) -> Option<PathBuf> {
    let python = if cfg!(windows) {
        Path::new("Scripts").join("python.exe")
    } else {
        Path::new("bin").join("python")
    };
    [".venv", "venv"]
        .iter()
        .map(|dir| workspace.map(|w| w.join(dir).join(&python)))
        .find_map(|path| path.filter(|p| p.is_file()))
}

/// A Kotlin file on its own: a script is run, a program compiled to a jar first.
fn kotlin_file(target: &Target, tools: &Tools) -> Result<Vec<(PathBuf, Vec<String>)>, String> {
    let kotlinc = tools.kotlinc()?;
    let file = target.file.to_string_lossy().into_owned();
    if file.to_ascii_lowercase().ends_with(".kts") {
        return Ok(vec![kotlinc.step(["-script".to_string(), file])]);
    }
    let jar = target.output.with_extension("jar");
    let jar = jar.to_string_lossy().into_owned();
    Ok(vec![
        kotlinc.step([file.as_str(), "-include-runtime", "-d", &jar]),
        (tools.java(false)?, vec!["-jar".into(), jar]),
    ])
}

/// The user's executor for the file: by ".ext" first, then by language id. A single
/// step may be written as one list of words.
fn user_executor(
    file: &Path,
    language: Option<&str>,
    settings: &Map<String, Value>,
) -> Result<Option<Vec<Vec<String>>>, String> {
    let Some(map) = settings.get(EXECUTOR_MAP) else {
        return Ok(None);
    };
    let Some(map) = map.as_object() else {
        return Err(format!("{EXECUTOR_MAP} must be an object."));
    };
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()));
    let Some((key, value)) = ext
        .as_deref()
        .and_then(|e| map.get_key_value(e))
        .or_else(|| language.and_then(|l| map.get_key_value(l)))
    else {
        return Ok(None);
    };
    let bad = || {
        format!(
            "{EXECUTOR_MAP}.{key} must be a list of words (program first), or a list of such \
             lists for several steps: at most {MAX_STEPS} steps of {MAX_WORDS} words."
        )
    };
    let list = value.as_array().filter(|l| !l.is_empty()).ok_or_else(bad)?;
    let steps: Vec<&Vec<Value>> = if list.iter().all(Value::is_string) {
        vec![list]
    } else {
        list.iter()
            .map(|s| s.as_array().filter(|s| !s.is_empty()))
            .collect::<Option<_>>()
            .ok_or_else(bad)?
    };
    if steps.len() > MAX_STEPS {
        return Err(bad());
    }
    steps
        .into_iter()
        .map(|step| {
            if step.len() > MAX_WORDS {
                return None;
            }
            step.iter()
                .map(|w| {
                    w.as_str()
                        .filter(|w| w.len() <= MAX_WORD_LEN && !w.contains('\0'))
                        .map(str::to_string)
                })
                .collect::<Option<Vec<String>>>()
        })
        .collect::<Option<Vec<_>>>()
        .map(Some)
        .ok_or_else(bad)
}

/// Fills in variables and finds each step's program. `Err` names a program that was
/// not found (or may not be run).
fn resolve(
    steps: &[Vec<String>],
    vars: &Vars,
    find: &impl Fn(&str) -> Option<PathBuf>,
) -> Result<Vec<(PathBuf, Vec<String>)>, String> {
    steps
        .iter()
        .map(|step| {
            let mut words = step.iter().map(|w| vars.fill(w));
            let program = words.next().ok_or_else(|| "a step".to_string())??;
            let args = words.collect::<Result<Vec<_>, _>>()?;
            let path = Path::new(&program);
            let found = if path.is_absolute() {
                // A compiled program does not exist until the step before builds it.
                Some(path.to_path_buf())
            } else if path.components().count() == 1 {
                find(&program)
            } else {
                // "./tool" or "bin/tool" relative to some folder: never.
                None
            };
            let found = found.ok_or_else(|| program.clone())?;
            if is_batch_file(&found) {
                // cmd.exe would read the file name as part of a command line.
                return Err(format!(
                    "{program} (a batch file; give the program it starts instead)"
                ));
            }
            Ok((found, args))
        })
        .collect()
}

fn is_batch_file(path: &Path) -> bool {
    cfg!(windows)
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// The variables an executor may use, with VS Code's names.
struct Vars {
    pairs: [(&'static str, String); 7],
}

impl Vars {
    fn new(target: &Target) -> Self {
        let file = target.file;
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let os = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
        Self {
            pairs: [
                ("file", text(file)),
                ("fileDirname", text(parent(file))),
                ("fileBasename", os(file.file_name()).unwrap_or_default()),
                (
                    "fileBasenameNoExtension",
                    os(file.file_stem()).unwrap_or_default(),
                ),
                (
                    "fileExtname",
                    os(file.extension())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_default(),
                ),
                (
                    "workspaceFolder",
                    text(target.workspace.unwrap_or(parent(target.source))),
                ),
                ("output", text(target.output)),
            ],
        }
    }

    /// `word` with every `${name}` replaced. An unknown name is an error, so a typo
    /// never runs something unintended.
    fn fill(&self, word: &str) -> Result<String, String> {
        let mut out = String::with_capacity(word.len());
        let mut rest = word;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after
                .find('}')
                .ok_or_else(|| format!("{word} (an unclosed ${{)"))?;
            let name = &after[..end];
            let value = self
                .pairs
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v)
                .ok_or_else(|| format!("${{{name}}} (an unknown variable)"))?;
            out.push_str(value);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The arguments for `knurl-run`: each step as its word count, then its words.
pub(crate) fn helper_args(plan: &Plan) -> Vec<String> {
    let mut args = Vec::new();
    for (program, words) in &plan.steps {
        args.push((words.len() + 1).to_string());
        args.push(program.to_string_lossy().into_owned());
        args.extend(words.iter().cloned());
    }
    args
}

/// Where a compiled program for `source` goes inside `dir`: one per source file, so
/// runs reuse it and the folder stays small.
pub(crate) fn output_path(dir: &Path, source: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    let stem: String = source
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(40)
        .collect();
    let name = format!(
        "{stem}-{:016x}{}",
        hasher.finish(),
        std::env::consts::EXE_SUFFIX
    );
    dir.join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("C:\\w")
        } else {
            PathBuf::from("/w")
        }
    }

    /// Programs "installed" for a test: found at /bin/NAME.
    fn finder(installed: &'static [&'static str]) -> impl Fn(&str) -> Option<PathBuf> {
        move |name| {
            installed
                .contains(&name)
                .then(|| root().join("bin").join(name))
        }
    }

    fn settings(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn run(
        file: &str,
        settings: &Map<String, Value>,
        installed: &'static [&'static str],
    ) -> Result<Plan, String> {
        let file = file.split('/').fold(root(), |p, part| p.join(part));
        let output = root().join("out").join("prog");
        let workspace = root();
        plan(
            &Target {
                file: &file,
                source: &file,
                workspace: Some(&workspace),
                output: &output,
            },
            settings,
            &tools(&finder(installed)),
        )
    }

    /// Tools found with `find` only: no environment, no home folder.
    fn tools(find: &dyn Fn(&str) -> Option<PathBuf>) -> Tools<'_> {
        Tools {
            find,
            env: &|_| None,
            home: None,
        }
    }

    fn words(plan: &Plan) -> Vec<Vec<String>> {
        plan.steps
            .iter()
            .map(|(p, a)| {
                let mut w = vec![p.file_name().unwrap().to_string_lossy().into_owned()];
                w.extend(a.iter().cloned());
                w
            })
            .collect()
    }

    #[test]
    fn languages_come_from_extensions() {
        assert_eq!(language_id(Path::new("a/b.PY")), Some("python"));
        assert_eq!(language_id(Path::new("x.cc")), Some("cpp"));
        assert_eq!(language_id(Path::new("Makefile")), None);
        assert_eq!(language_id(Path::new("notes.txt")), None);
    }

    #[test]
    fn the_first_installed_alternative_is_used() {
        let file = root()
            .join("src")
            .join("app.ts")
            .to_string_lossy()
            .into_owned();
        let plan = run("src/app.ts", &Map::new(), &["bun", "deno"]).unwrap();
        assert_eq!(words(&plan), [vec!["bun".to_string(), file]]);
        // The program starts in the file's folder.
        assert_eq!(plan.cwd, root().join("src"));
        let err = run("src/app.ts", &Map::new(), &[]).unwrap_err();
        assert!(err.starts_with("node was not found"), "{err}");
    }

    #[test]
    fn compiled_languages_build_then_run_the_output() {
        let plan = run("main.c", &Map::new(), &["clang"]).unwrap();
        let out = root().join("out").join("prog");
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].0, root().join("bin").join("clang"));
        assert_eq!(plan.steps[0].1.last().unwrap(), &out.to_string_lossy());
        assert_eq!(plan.steps[1], (out, Vec::new()));
        assert_eq!(
            helper_args(&plan)[..2],
            [
                "4".to_string(),
                root()
                    .join("bin")
                    .join("clang")
                    .to_string_lossy()
                    .into_owned()
            ]
        );
    }

    #[test]
    fn user_executors_win_and_are_checked() {
        let s = settings(
            json!({ EXECUTOR_MAP: { "python": ["python3", "-X", "utf8", "${fileBasename}"] } }),
        );
        let plan = run("tool.py", &s, &["python3", "python"]).unwrap();
        assert_eq!(words(&plan), [["python3", "-X", "utf8", "tool.py"]]);
        // An extension key beats the language id, and several steps are lists.
        let s = settings(json!({ EXECUTOR_MAP: {
            "python": ["python"],
            ".py": [["mypy", "${file}"], ["python", "${file}"]],
        }}));
        assert_eq!(run("t.py", &s, &["mypy", "python"]).unwrap().steps.len(), 2);
        // Even a language the defaults do not know.
        let s = settings(json!({ EXECUTOR_MAP: { ".scm": ["guile", "${file}"] } }));
        assert!(run("a.scm", &s, &["guile"]).is_ok());
        assert!(
            run("a.scm", &Map::new(), &["guile"])
                .unwrap_err()
                .contains("does not know")
        );

        for bad in [
            json!("python a.py"),
            json!([]),
            json!([["python"], 3]),
            json!(["python", "${fil}"]),
            json!(["python", "${file"]),
            json!(["./venv/python", "${file}"]),
            json!(vec![vec!["x"]; MAX_STEPS + 1]),
            json!(vec!["x"; MAX_WORDS + 1]),
        ] {
            let s = settings(json!({ EXECUTOR_MAP: { "python": bad.clone() } }));
            assert!(run("a.py", &s, &["python", "x"]).is_err(), "{bad}");
        }
        assert!(run("a.py", &settings(json!({ EXECUTOR_MAP: [] })), &["python"]).is_err());
    }

    #[test]
    fn variables_are_filled_whole_and_never_split() {
        let file = root().join("my dir").join("a b.py");
        let output = root().join("out");
        let target = Target {
            file: &file,
            source: &file,
            workspace: None,
            output: &output,
        };
        let vars = Vars::new(&target);
        assert_eq!(
            vars.fill("${fileBasenameNoExtension}${fileExtname}")
                .unwrap(),
            "a b.py"
        );
        assert_eq!(
            vars.fill("${workspaceFolder}").unwrap(),
            root().join("my dir").to_string_lossy()
        );
        assert_eq!(
            vars.fill("--out=${output}").unwrap(),
            format!("--out={}", output.display())
        );
        assert!(vars.fill("${env:HOME}").is_err());
        assert_eq!(vars.fill("plain $HOME").unwrap(), "plain $HOME");
    }

    #[test]
    fn the_working_folder_can_be_the_workspace() {
        let s = settings(json!({ CWD: "workspaceFolder" }));
        assert_eq!(run("src/x.js", &s, &["node"]).unwrap().cwd, root());
    }

    #[cfg(windows)]
    #[test]
    fn batch_files_are_never_run() {
        let finder = |name: &str| Some(PathBuf::from(format!("C:\\npm\\{name}.cmd")));
        let file = root().join("a.ts");
        let err = plan(
            &Target {
                file: &file,
                source: &file,
                workspace: None,
                output: &root(),
            },
            &Map::new(),
            &tools(&finder),
        )
        .unwrap_err();
        assert!(err.contains("batch file"), "{err}");
    }

    #[test]
    fn projects_around_the_file_are_used() {
        let dir = std::env::temp_dir().join(format!("knurl-run-code-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = dir.as_path();
        std::fs::create_dir_all(ws.join("app").join("src").join("bin")).unwrap();
        std::fs::write(ws.join("app").join("Cargo.toml"), "[package]").unwrap();
        let tool = ws.join("app").join("src").join("bin").join("tool.rs");
        let output = ws.join("out");
        let target = Target {
            file: &tool,
            source: &tool,
            workspace: Some(ws),
            output: &output,
        };
        let cargo = plan(&target, &Map::new(), &tools(&finder(&["cargo", "rustc"]))).unwrap();
        assert_eq!(cargo.cwd, ws.join("app"));
        assert_eq!(cargo.steps[0].1[1..3], ["--bin".to_string(), "tool".into()]);

        let venv_python = if cfg!(windows) {
            ws.join(".venv").join("Scripts").join("python.exe")
        } else {
            ws.join(".venv").join("bin").join("python")
        };
        std::fs::create_dir_all(venv_python.parent().unwrap()).unwrap();
        std::fs::write(&venv_python, "").unwrap();
        let script = ws.join("main.py");
        let target = Target {
            file: &script,
            source: &script,
            workspace: Some(ws),
            output: &output,
        };
        let venv = plan(
            &target,
            &Map::new(),
            &tools(&finder(&["python", "python3"])),
        )
        .unwrap();
        assert_eq!(venv.steps[0].0, venv_python);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outputs_are_one_per_source_with_safe_names() {
        let dir = root();
        let a = output_path(&dir, Path::new("/x/my prog;rm.c"));
        assert_eq!(a, output_path(&dir, Path::new("/x/my prog;rm.c")));
        assert_ne!(a, output_path(&dir, Path::new("/y/my prog;rm.c")));
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("myprogrm-"), "{name}");
        assert_eq!(a.parent(), Some(dir.as_path()));
    }
}
