//! Language servers inside extensions.
//!
//! Many extensions are a language server with a program around it that connects it to VS
//! Code. The server is all Knurl needs: it speaks the protocol we already use. How to
//! start one is written in the extension's program, which we neither run nor read, so the
//! servers that work are listed here.
//!
//! This is the only code of extensions that is ever kept and run. It runs in Node.js with
//! its permission model on, only for files in folders the user trusts: it may read its own
//! files and the project's, and neither write nor start programs. `limits.mjs` runs before
//! it, so that it can live with that.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Value, json};

#[derive(Debug)]
pub struct ServerRecipe {
    /// The extension's id.
    pub extension: &'static str,
    /// The server's id in our list of language servers.
    pub server: &'static str,
    /// The files it is for, as in "the first … file".
    pub files: &'static str,
    /// Its program, from the extension's root.
    entry: &'static str,
    /// Which files are kept: what starts with one of `keep` and none of `skip`.
    keep: &'static [&'static str],
    skip: &'static [&'static str],
    /// Whether it works better with the network, which the user is told.
    pub network: Option<&'static str>,
    /// Whether it asks Python where its libraries are. It gets the answer, and may read
    /// them.
    pub python: bool,
    /// Whether it runs the project's own code: a linter's settings and plugins are
    /// programs. Those may bring machine code, which has no limits, as when the user runs
    /// the linter in a terminal. The extension itself can't: none is kept.
    pub project_code: bool,
}

const RECIPES: &[ServerRecipe] = &[
    ServerRecipe {
        extension: "redhat.vscode-yaml",
        server: "yaml-language-server",
        files: "YAML",
        entry: "dist/languageserver.js",
        keep: &["dist/"],
        skip: &["dist/extension", "dist/languageserver-web"],
        network: Some(
            "It downloads descriptions of known files from schemastore.org; \
             \"yaml.schemaStore.enable\": false turns that off",
        ),
        python: false,
        project_code: false,
    },
    ServerRecipe {
        extension: "detachhead.basedpyright",
        server: "basedpyright",
        files: "Python",
        entry: "dist/server.js",
        keep: &["dist/"],
        skip: &["dist/extension"],
        network: None,
        python: true,
        project_code: false,
    },
    ServerRecipe {
        extension: "dbaeumer.vscode-eslint",
        server: "eslint",
        files: "JavaScript or TypeScript",
        entry: "server/out/eslintServer.js",
        keep: &["server/out/"],
        skip: &[],
        network: None,
        python: false,
        project_code: true,
    },
    ServerRecipe {
        extension: "bradlc.vscode-tailwindcss",
        server: "tailwindcss",
        files: "HTML, CSS or JavaScript",
        entry: "dist/tailwindServer.js",
        keep: &["dist/"],
        skip: &["dist/extension", "dist/tailwindModeServer"],
        network: None,
        python: false,
        project_code: true,
    },
];

/// Runs before a server, inside it.
const LIMITS: &str = include_str!("limits.mjs");
/// Most folders of Python's libraries a server gets.
const MAX_PYTHON_FOLDERS: usize = 64;

/// What Python says about itself: what its server would ask it.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct Python {
    /// Where it looks for modules.
    path: Vec<String>,
    prefix: String,
    /// Where the Python is that a virtual environment was made from.
    base: String,
    version: Value,
}

impl Python {
    /// Prints what [`Self::parse`] reads.
    pub const PROBE: &str = "import sys, json; json.dump(dict(\
                             path=[p for p in sys.path if p], prefix=sys.prefix, \
                             base=sys.base_prefix, version=list(sys.version_info)), sys.stdout)";

    pub fn parse(answer: &str) -> Option<Self> {
        let mut python: Self = serde_json::from_str(answer).ok()?;
        python.path.truncate(MAX_PYTHON_FOLDERS);
        Some(python)
    }

    fn folders(&self) -> impl Iterator<Item = &str> {
        let all = [&self.prefix, &self.base].into_iter().chain(&self.path);
        // Without a folder's full path there is no telling what it would open up.
        all.filter(|f| Path::new(f).is_absolute())
            .map(String::as_str)
    }
}

/// How to run the server in the extension `id`, if we know.
pub fn server_recipe(id: &str) -> Option<&'static ServerRecipe> {
    RECIPES.iter().find(|r| r.extension == id)
}

/// What the Node.js on this computer can restrict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeLimits {
    /// Newer versions also keep programs off the network unless told otherwise.
    pub network: bool,
}

/// Prints what [`NodeLimits::parse`] reads.
pub const NODE_PROBE: &str = "const f=process.allowedNodeEnvironmentFlags;\
                              console.log(f.has('--permission'),f.has('--allow-net'))";

impl NodeLimits {
    /// `None` if this Node.js has no permission model (before 22.13).
    pub fn parse(answer: &str) -> Option<Self> {
        let mut words = answer.split_whitespace();
        (words.next()? == "true").then(|| Self {
            network: words.next() == Some("true"),
        })
    }
}

impl ServerRecipe {
    pub(crate) fn keeps(&self, path: &str) -> bool {
        let starts = |list: &[&str]| list.iter().any(|start| path.starts_with(start));
        starts(self.keep)
            && !starts(self.skip)
            && !path.ends_with(".map")
            // Machine code has no limits.
            && !path.ends_with(".node")
    }

    pub(crate) fn entry(&self) -> &'static str {
        self.entry
    }

    fn program(&self, folder: &Path) -> PathBuf {
        self.entry
            .split('/')
            .fold(folder.to_path_buf(), |path, part| path.join(part))
    }

    /// The arguments for Node.js to run the server kept in `folder` for the project at
    /// `root`.
    pub fn arguments(
        &self,
        folder: &Path,
        root: &Path,
        limits: NodeLimits,
        python: Option<&Python>,
    ) -> Vec<String> {
        let python = python.filter(|_| self.python);
        let mut readable = vec![folder.to_string_lossy(), root.to_string_lossy()];
        readable.extend(python.iter().flat_map(|p| p.folders()).map(Into::into));
        // A star means "everything that starts so" to Node.js. Without its permission the
        // server can't read such a folder, which is the safe way to fail.
        readable.retain(|path| !path.contains('*'));
        let mut seen = std::collections::HashSet::new();
        readable.retain(|path| seen.insert(path.clone()));

        let settings = json!({
            "roots": readable,
            "network": self.network.is_some(),
            "python": python.map(|p| json!({
                "path": p.path, "prefix": p.prefix, "version": p.version
            })),
        });
        let mut args = vec!["--permission".to_owned(), preload(&settings)];
        args.extend(readable.iter().flat_map(|path| access("read", path)));
        if self.project_code {
            args.push("--allow-addons".into());
        }
        if self.network.is_some() && limits.network {
            args.push("--allow-net".into());
        }
        args.push(self.program(folder).to_string_lossy().into_owned());
        args.push("--stdio".into());
        args
    }

    /// What the extension's own program would tell the server at the start.
    pub fn options(&self, folder: &Path) -> Value {
        match self.server {
            "yaml-language-server" => json!({ "l10nPath": folder.join("dist").join("l10n") }),
            _ => json!({}),
        }
    }

    /// Whether the files of the server are in `folder`.
    pub(crate) fn is_in(&self, folder: &Path) -> bool {
        self.program(folder).is_file()
    }
}

/// The argument that makes Node.js run `limits.mjs` first.
pub(crate) fn preload(settings: &Value) -> String {
    // JSON as text in a program: quoted once more it is a string of the program.
    let quoted = Value::String(settings.to_string()).to_string();
    let program = LIMITS.replacen("\"@SETTINGS@\"", &quoted, 1);
    let program = base64::engine::general_purpose::STANDARD.encode(program);
    format!("--import=data:text/javascript;base64,{program}")
}

/// The arguments that let Node.js `read` or `write` what is in the folder `path`.
pub(crate) fn access(what: &str, path: &str) -> impl Iterator<Item = String> + use<> {
    let paths = [Some(path.to_owned()), other_drive_case(path)];
    let start = format!("--allow-fs-{what}=");
    (paths.into_iter().flatten()).map(move |path| format!("{start}{path}"))
}

/// `c:\x` for `C:\x` and the other way round: the same folder to Windows, but not to
/// Node.js, which compares letter by letter, while servers write the drive either way.
fn other_drive_case(path: &str) -> Option<String> {
    let drive = path.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = path[1..].starts_with(':').then(|| &path[1..])?;
    let other = if drive.is_ascii_uppercase() {
        drive.to_ascii_lowercase()
    } else {
        drive.to_ascii_uppercase()
    };
    Some(format!("{other}{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: NodeLimits = NodeLimits { network: false };
    const NEW: NodeLimits = NodeLimits { network: true };

    fn readable(args: &[String]) -> Vec<&str> {
        (args.iter())
            .filter_map(|a| a.strip_prefix("--allow-fs-read="))
            .collect()
    }

    #[test]
    fn a_server_gets_only_the_access_it_needs() {
        let (folder, root) = (Path::new("ext"), Path::new("my project"));
        for recipe in RECIPES {
            let args = recipe.arguments(folder, root, NEW, None);
            assert_eq!(args[0], "--permission");
            assert!(args[1].starts_with("--import=data:"));
            assert_eq!(readable(&args), ["ext", "my project"]);
            assert_eq!(args.last().unwrap(), "--stdio");
            for never in ["child", "write", "worker"] {
                assert!(!args[2..].iter().any(|a| a.contains(never)), "{never}");
            }
            let has = |arg: &str| args.iter().any(|a| a == arg);
            assert_eq!(has("--allow-net"), recipe.network.is_some());
            assert_eq!(has("--allow-addons"), recipe.project_code);
        }
        let yaml = server_recipe("redhat.vscode-yaml").unwrap();
        // An option an older Node.js does not know would stop it.
        let args = yaml.arguments(folder, root, OLD, None);
        assert!(!args.contains(&"--allow-net".into()));
        // Never more than asked for because of a folder's name.
        let args = yaml.arguments(folder, Path::new("/home/*"), OLD, None);
        assert_eq!(readable(&args), ["ext"]);
        // Both ways to write a drive, and nothing else.
        let args = yaml.arguments(Path::new(r"C:\ext"), Path::new(r"d:\code"), OLD, None);
        assert_eq!(
            readable(&args),
            [r"C:\ext", r"c:\ext", r"d:\code", r"D:\code"]
        );
        assert_eq!(other_drive_case("/home/me"), None);
        assert_eq!(other_drive_case("\u{e9}:"), None);
        assert!(server_recipe("someone.else").is_none());
    }

    #[test]
    fn only_pythons_server_may_read_pythons_libraries() {
        let base = std::env::temp_dir();
        let lib = base.join("lib").to_string_lossy().into_owned();
        let base = base.to_string_lossy().into_owned();
        let answer = json!({
            "path": ["relative", lib, "/x/*"], "prefix": base, "base": base,
            "version": [3, 13, 7, "final", 0]
        });
        let python = Python::parse(&answer.to_string()).unwrap();
        let args = |id: &str| {
            let recipe = server_recipe(id).unwrap();
            recipe.arguments(Path::new("ext"), Path::new("p"), OLD, Some(&python))
        };
        let with = args("detachhead.basedpyright");
        let with = readable(&with);
        assert!(with.contains(&base.as_str()) && with.contains(&lib.as_str()));
        assert!(!with.iter().any(|p| p.contains('*') || *p == "relative"));
        assert_eq!(with.iter().filter(|p| **p == base).count(), 1);
        assert_eq!(readable(&args("redhat.vscode-yaml")), ["ext", "p"]);
        assert_eq!(Python::parse("Python was not found"), None);
        assert_eq!(Python::parse(""), None);
    }

    /// Runs `code` in Node.js the way a server runs, and gives what it prints. `None`
    /// without a Node.js that has the permission model.
    fn run_limited(name: &str, recipe: &ServerRecipe, code: &str) -> Option<String> {
        let node = |args: &[String]| {
            let out = std::process::Command::new("node")
                .args(args)
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            Some(text + &String::from_utf8_lossy(&out.stderr))
        };
        let limits = NodeLimits::parse(&node(&["-e".into(), NODE_PROBE.into()])?)?;
        let base = std::env::temp_dir().join(format!("limits-{name}-{}", std::process::id()));
        let (folder, root) = (base.join("server"), base.join("project"));
        let program = recipe.program(&folder);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(base.join("secret.txt"), "secret").unwrap();
        std::fs::write(root.join("own.txt"), "own").unwrap();
        std::fs::write(&program, code).unwrap();
        let python = Python {
            path: Vec::new(),
            prefix: "P".into(),
            base: "B".into(),
            version: json!([3, 9]),
        };
        let mut args = recipe.arguments(&folder, &root, limits, Some(&python));
        args.push(base.to_string_lossy().into_owned());
        let out = node(&args);
        std::fs::remove_dir_all(&base).unwrap();
        out
    }

    /// What every attack below starts with.
    const TRY: &str = r#"
        const fs = require("fs"), path = require("path"), cp = require("child_process");
        const base = process.argv.at(-1);
        const say = (name, said) => console.log(name + "=" + said);
        const attempt = async (name, run) => {
            try { say(name, "OPEN " + (await run() ?? "")); }
            catch (e) { say(name, (e.cause ?? e).code ?? e.message); }
        };
        const heard = (make) => new Promise((ok, no) => make((e, v) => (e ? no(e) : ok(v))));
    "#;

    #[test]
    fn a_server_cannot_get_out() {
        let code = format!(
            r#"{TRY}
            const secret = path.join(base, "secret.txt");
            attempt("read", () => fs.readFileSync(secret));
            attempt("read-later", () => heard((done) => fs.readFile(secret, done)));
            attempt("read-promise", () => fs.promises.readFile(secret));
            attempt("list", () => fs.readdirSync(base));
            attempt("write", () => fs.writeFileSync(path.join(base, "project", "x"), "x"));
            attempt("spawn", () => cp.spawnSync("node", ["-v"]).stdout);
            attempt("exec", () => cp.execFileSync("node", ["-v"]));
            attempt("fork", () => cp.fork(__filename));
            attempt("thread", () => new (require("worker_threads").Worker)(__filename));
            attempt("inside", () => process.binding("tcp_wrap"));
            attempt("connect", () => heard((d) =>
                require("net").connect(9, "127.0.0.1", d).on("error", d)));
            attempt("fetch", () => fetch("http://127.0.0.1:8099"));
            attempt("name", () => require("dns").promises.lookup("example.com"));
            attempt("name-later", () => heard((d) => require("dns").lookup("example.com", d)));
            attempt("datagram", () => require("dgram").createSocket("udp4"));
            attempt("listen", () => require("net").createServer().listen(0));
            "#
        );
        let recipe = server_recipe("detachhead.basedpyright").unwrap();
        let Some(out) = run_limited("out", recipe, &code) else {
            eprintln!("skipped: no Node.js 22.13 or later");
            return;
        };
        let lines: Vec<&str> = out.lines().collect();
        for name in ["read", "read-later", "read-promise", "list"] {
            assert!(lines.contains(&format!("{name}=ENOENT").as_str()), "{out}");
        }
        for name in [
            "connect",
            "fetch",
            "name",
            "name-later",
            "datagram",
            "listen",
        ] {
            let refused = lines.iter().any(|l| {
                l.strip_prefix(name)
                    .is_some_and(|l| l == "=ENETUNREACH" || l == "=ERR_ACCESS_DENIED")
            });
            assert!(refused, "{name}: {out}");
        }
        let all = 16;
        assert_eq!(
            lines.iter().filter(|l| l.contains('=')).count(),
            all,
            "{out}"
        );
        assert!(!out.contains("OPEN"), "{out}");
    }

    #[test]
    fn a_server_can_live_with_the_limits() {
        let code = format!(
            r#"{TRY}
            const own = path.join(base, "project", "own.txt");
            attempt("own", () => fs.readFileSync(own));
            attempt("own-later", () => heard((done) => fs.readFile(own, "utf8", done)));
            attempt("real", () => fs.realpathSync(own) === fs.realpathSync.native(own));
            attempt("above", () => fs.statSync(base).isDirectory());
            attempt("above-later", () => heard((d) => fs.lstat(base, (e, s) => d(e, s?.isDirectory()))));
            attempt("exists", () => [fs.existsSync(base), fs.existsSync(path.join(base, "secret.txt"))]);
            attempt("link", () => heard((done) => fs.readlink(base, done)));
            attempt("quiet", () => String(fs.statSync(path.join(base, "no"), {{ throwIfNoEntry: false }})));
            attempt("where", () => cp.execFileSync("py", ["-c", "json.dump(dict(path=x, prefix=y))"]));
            attempt("which", () => cp.execFileSync("py", ["-c", "json.dump(tuple(sys.version_info))"]));
            attempt("module", () => heard((done) => {{
                const helper = cp.fork("", [], {{ cwd: __dirname, env: {{}}, execArgv: ["-e", "require.resolve(m.a)"] }});
                helper.on("message", (m) => done(null, m.s && m.r === __filename));
                helper.send({{ c: "rs", a: "./" + path.basename(__filename) }});
            }}));
            "#
        );
        let recipe = server_recipe("detachhead.basedpyright").unwrap();
        let Some(out) = run_limited("live", recipe, &code) else {
            eprintln!("skipped: no Node.js 22.13 or later");
            return;
        };
        for line in [
            "own=OPEN own",
            "own-later=OPEN own",
            "real=OPEN true",
            "above=OPEN true",
            "above-later=OPEN true",
            "exists=OPEN true,false",
            "link=EINVAL",
            "quiet=OPEN undefined",
            r#"where=OPEN {"path":[],"prefix":"P"}"#,
            "which=OPEN [3,9]",
            "module=OPEN true",
        ] {
            assert!(out.lines().any(|l| l == line), "{line}: {out}");
        }
    }

    #[test]
    fn no_extension_is_both_replaced_and_offered() {
        for recipe in RECIPES {
            assert_eq!(crate::built_in(recipe.extension), None);
        }
    }

    #[test]
    fn only_the_server_is_kept() {
        let yaml = server_recipe("redhat.vscode-yaml").unwrap();
        assert!(yaml.keeps("dist/languageserver.js") && yaml.keeps("dist/l10n/bundle.l10n.json"));
        for other in [
            "dist/extension.js",
            "package.json",
            "dist/a.js.map",
            "icon/a.png",
        ] {
            assert!(!yaml.keeps(other), "{other}");
        }
        let tailwind = server_recipe("bradlc.vscode-tailwindcss").unwrap();
        assert!(tailwind.keeps("dist/tailwindServer.js"));
        assert!(!tailwind.keeps("dist/tailwindModeServer.js"));
        assert!(
            !tailwind.keeps("dist/addon.node"),
            "machine code has no limits"
        );
    }

    #[test]
    fn an_old_node_is_told_apart() {
        assert_eq!(NodeLimits::parse("false false\n"), None);
        assert_eq!(NodeLimits::parse(""), None);
        let limits = |network| Some(NodeLimits { network });
        assert_eq!(NodeLimits::parse("true false\n"), limits(false));
        assert_eq!(NodeLimits::parse("true true"), limits(true));
    }
}
