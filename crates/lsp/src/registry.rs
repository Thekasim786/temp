//! Which language server serves which language, and where its project root is.
//!
//! Servers are not bundled: each language lists the servers it can use, in order of
//! preference, and the first one installed (found on PATH) is used.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::vue;

#[derive(Debug, PartialEq, Eq)]
pub struct ServerSpec {
    /// Stable id, used in settings ("languageServers.<id>") and as the key for
    /// configuration requests.
    pub id: &'static str,
    /// The program to look up on PATH.
    pub program: &'static str,
    pub args: &'static [&'static str],
    /// The editor's language names (as in `syntax::LANGUAGES`) it serves.
    pub languages: &'static [&'static str],
    /// Files or folders that mark a project root, nearest first wins.
    pub root_markers: &'static [&'static str],
    pub role: Role,
}

/// What a server is to the files of its languages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The language's own server.
    Own,
    /// It adds to the language's own server (a linter, a framework) and runs beside it, only
    /// for projects that use it: this is the package they name in their package.json.
    Helper(&'static str),
    /// It runs beside the language's own server, and is asked about symbols (definitions,
    /// references, renames) in its place.
    Symbols,
}

const fn server(
    id: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    languages: &'static [&'static str],
    root_markers: &'static [&'static str],
) -> ServerSpec {
    ServerSpec {
        id,
        program,
        args,
        languages,
        root_markers,
        role: Role::Own,
    }
}

/// Built-in servers, in order of preference within each language.
pub const SERVERS: &[ServerSpec] = &[
    server(
        "rust-analyzer",
        "rust-analyzer",
        &[],
        &["Rust"],
        &["Cargo.toml", "rust-project.json"],
    ),
    server(
        "tsgo",
        "tsgo",
        &["--lsp", "--stdio"],
        &["TypeScript", "TSX", "JavaScript"],
        &["tsconfig.json", "jsconfig.json", "package.json"],
    ),
    server(
        "typescript-language-server",
        "typescript-language-server",
        &["--stdio"],
        &["TypeScript", "TSX", "JavaScript"],
        &["tsconfig.json", "jsconfig.json", "package.json"],
    ),
    server(
        "basedpyright",
        "basedpyright-langserver",
        &["--stdio"],
        &["Python"],
        &[
            "pyproject.toml",
            "pyrightconfig.json",
            "setup.py",
            "setup.cfg",
        ],
    ),
    server(
        "pyright",
        "pyright-langserver",
        &["--stdio"],
        &["Python"],
        &[
            "pyproject.toml",
            "pyrightconfig.json",
            "setup.py",
            "setup.cfg",
        ],
    ),
    server("gopls", "gopls", &[], &["Go"], &["go.work", "go.mod"]),
    server(
        "clangd",
        "clangd",
        &[],
        &["C", "C++", "Objective-C", "Objective-C++"],
        &["compile_commands.json", "compile_flags.txt", ".clangd"],
    ),
    server(
        "jdtls",
        "jdtls",
        &[],
        &["Java"],
        &[
            "settings.gradle",
            "settings.gradle.kts",
            "build.gradle",
            "build.gradle.kts",
            "pom.xml",
        ],
    ),
    server(
        "dart",
        "dart",
        &["language-server", "--protocol=lsp"],
        &["Dart"],
        &["pubspec.yaml"],
    ),
    server(
        "kotlin-lsp",
        "kotlin-lsp",
        &["--stdio"],
        &["Kotlin"],
        &[
            "settings.gradle",
            "settings.gradle.kts",
            "build.gradle",
            "build.gradle.kts",
            "pom.xml",
        ],
    ),
    server(
        "kotlin-language-server",
        "kotlin-language-server",
        &[],
        &["Kotlin"],
        &[
            "settings.gradle",
            "settings.gradle.kts",
            "build.gradle",
            "build.gradle.kts",
            "pom.xml",
        ],
    ),
    server(
        "sourcekit-lsp",
        "sourcekit-lsp",
        &[],
        &["Swift"],
        &["Package.swift"],
    ),
    server("csharp-ls", "csharp-ls", &[], &["C#"], &[]),
    server(
        "omnisharp",
        "OmniSharp",
        &["--languageserver"],
        &["C#", "Visual Basic"],
        &[],
    ),
    server(
        "fsautocomplete",
        "fsautocomplete",
        &["--adaptive-lsp-server-enabled"],
        &["F#"],
        &[],
    ),
    server("ruby-lsp", "ruby-lsp", &[], &["Ruby"], &["Gemfile"]),
    server(
        "solargraph",
        "solargraph",
        &["stdio"],
        &["Ruby"],
        &["Gemfile"],
    ),
    server(
        "intelephense",
        "intelephense",
        &["--stdio"],
        &["PHP"],
        &["composer.json"],
    ),
    server(
        "phpactor",
        "phpactor",
        &["language-server"],
        &["PHP"],
        &["composer.json"],
    ),
    server(
        "metals",
        "metals",
        &[],
        &["Scala"],
        &["build.sbt", "build.sc", "build.mill"],
    ),
    server(
        "clojure-lsp",
        "clojure-lsp",
        &[],
        &["Clojure"],
        &["deps.edn", "project.clj", "shadow-cljs.edn", "bb.edn"],
    ),
    server(
        "groovy-language-server",
        "groovy-language-server",
        &[],
        &["Groovy"],
        &[
            "settings.gradle",
            "settings.gradle.kts",
            "build.gradle",
            "build.gradle.kts",
            "pom.xml",
        ],
    ),
    server(
        "lua-language-server",
        "lua-language-server",
        &[],
        &["Lua"],
        &[".luarc.json", ".luarc.jsonc"],
    ),
    server(
        "perlnavigator",
        "perlnavigator",
        &["--stdio"],
        &["Perl"],
        &[],
    ),
    server(
        "r-languageserver",
        "R",
        &["--no-echo", "-e", "languageserver::run()"],
        &["R"],
        &[],
    ),
    server(
        "julia-language-server",
        "julia",
        &[
            "--startup-file=no",
            "--history-file=no",
            "-e",
            "using LanguageServer; runserver()",
        ],
        &["Julia"],
        &["Project.toml"],
    ),
    server(
        "haskell-language-server",
        "haskell-language-server-wrapper",
        &["--lsp"],
        &["Haskell"],
        &["hie.yaml", "cabal.project", "stack.yaml", "package.yaml"],
    ),
    server(
        "ocamllsp",
        "ocamllsp",
        &[],
        &["OCaml"],
        &["dune-project", "dune-workspace"],
    ),
    server("elixir-ls", "elixir-ls", &[], &["Elixir"], &["mix.exs"]),
    server(
        "elp",
        "elp",
        &["server"],
        &["Erlang"],
        &["rebar.config", "erlang.mk"],
    ),
    server("gleam", "gleam", &["lsp"], &["Gleam"], &["gleam.toml"]),
    server(
        "elm-language-server",
        "elm-language-server",
        &[],
        &["Elm"],
        &["elm.json"],
    ),
    server("zls", "zls", &[], &["Zig"], &["build.zig", "zls.json"]),
    server("nimlangserver", "nimlangserver", &[], &["Nim"], &[]),
    server(
        "crystalline",
        "crystalline",
        &[],
        &["Crystal"],
        &["shard.yml"],
    ),
    server("serve-d", "serve-d", &[], &["D"], &["dub.json", "dub.sdl"]),
    server("ols", "ols", &[], &["Odin"], &["ols.json"]),
    server("v-analyzer", "v-analyzer", &[], &["V"], &["v.mod"]),
    server(
        "fortls",
        "fortls",
        &[],
        &["Fortran"],
        &[".fortls", ".fortlsrc"],
    ),
    server(
        "ada_language_server",
        "ada_language_server",
        &[],
        &["Ada"],
        &["alire.toml"],
    ),
    server("pasls", "pasls", &[], &["Pascal"], &[]),
    server(
        "cobol-language-support",
        "cobol-language-support",
        &[],
        &["COBOL"],
        &[],
    ),
    server("asm-lsp", "asm-lsp", &[], &["Assembly"], &[".asm-lsp.toml"]),
    server(
        "racket-langserver",
        "racket",
        &["--lib", "racket-langserver"],
        &["Lisp"],
        &[],
    ),
    server(
        "matlab-language-server",
        "matlab-language-server",
        &["--stdio"],
        &["MATLAB"],
        &[],
    ),
    server(
        "solidity-language-server",
        "nomicfoundation-solidity-language-server",
        &["--stdio"],
        &["Solidity"],
        &["foundry.toml", "hardhat.config.js", "hardhat.config.ts"],
    ),
    server(
        "verible-verilog-ls",
        "verible-verilog-ls",
        &[],
        &["Verilog"],
        &["verible.filelist"],
    ),
    server("svls", "svls", &[], &["Verilog"], &[".svls.toml"]),
    server("vhdl_ls", "vhdl_ls", &[], &["VHDL"], &["vhdl_ls.toml"]),
    server("glsl_analyzer", "glsl_analyzer", &[], &["Shader"], &[]),
    server(
        "svelteserver",
        "svelteserver",
        &["--stdio"],
        &["Svelte"],
        &["svelte.config.js", "package.json"],
    ),
    server(
        vue::SERVER,
        "vue-language-server",
        &["--stdio"],
        &["Vue"],
        &["package.json"],
    ),
    server(
        "rescript-language-server",
        "rescript-language-server",
        &["--stdio"],
        &["ReScript"],
        &["rescript.json", "bsconfig.json"],
    ),
    server(
        "coffeesense",
        "coffeesense-language-server",
        &["--stdio"],
        &["CoffeeScript"],
        &["package.json"],
    ),
    server(
        "vscode-json-language-server",
        "vscode-json-language-server",
        &["--stdio"],
        &["JSON"],
        &[],
    ),
    server(
        "vscode-css-language-server",
        "vscode-css-language-server",
        &["--stdio"],
        &["CSS", "SCSS", "Less"],
        &[],
    ),
    server(
        "vscode-html-language-server",
        "vscode-html-language-server",
        &["--stdio"],
        &["HTML"],
        &[],
    ),
    server(
        "yaml-language-server",
        "yaml-language-server",
        &["--stdio"],
        &["YAML"],
        &[],
    ),
    server("taplo", "taplo", &["lsp", "stdio"], &["TOML"], &[]),
    server("lemminx", "lemminx", &[], &["XML"], &[]),
    server(
        "marksman",
        "marksman",
        &["server"],
        &["Markdown"],
        &[".marksman.toml"],
    ),
    server(
        "esbonio",
        "esbonio",
        &["server"],
        &["reStructuredText"],
        &["conf.py"],
    ),
    server(
        "texlab",
        "texlab",
        &[],
        &["LaTeX"],
        &[".latexmkrc", ".texlabroot", "Tectonic.toml"],
    ),
    server("tinymist", "tinymist", &[], &["Typst"], &["typst.toml"]),
    server(
        "graphql-lsp",
        "graphql-lsp",
        &["server", "-m", "stream"],
        &["GraphQL"],
        &[
            ".graphqlrc",
            ".graphqlrc.yml",
            ".graphqlrc.json",
            "graphql.config.js",
        ],
    ),
    server(
        "buf",
        "buf",
        &["lsp", "serve"],
        &["Protocol Buffers"],
        &["buf.yaml", "buf.work.yaml"],
    ),
    server(
        "protols",
        "protols",
        &[],
        &["Protocol Buffers"],
        &["protols.toml"],
    ),
    server(
        "prisma-language-server",
        "prisma-language-server",
        &["--stdio"],
        &["Prisma"],
        &[],
    ),
    server("sqls", "sqls", &[], &["SQL"], &[]),
    server(
        "bash-language-server",
        "bash-language-server",
        &["start"],
        &["Shell"],
        &[],
    ),
    server(
        "vim-language-server",
        "vim-language-server",
        &["--stdio"],
        &["Vim Script"],
        &[],
    ),
    server(
        "awk-language-server",
        "awk-language-server",
        &[],
        &["AWK"],
        &[],
    ),
    server("tclsp", "tclsp", &[], &["Tcl"], &["tclint.toml", ".tclint"]),
    server(
        "docker-language-server",
        "docker-language-server",
        &["start", "--stdio"],
        &["Dockerfile"],
        &[],
    ),
    server(
        "docker-langserver",
        "docker-langserver",
        &["--stdio"],
        &["Dockerfile"],
        &[],
    ),
    server(
        "terraform-ls",
        "terraform-ls",
        &["serve"],
        &["Terraform"],
        &[".terraform", ".terraform.lock.hcl"],
    ),
    server(
        "tofu-ls",
        "tofu-ls",
        &["serve"],
        &["Terraform"],
        &[".terraform", ".terraform.lock.hcl"],
    ),
    server("nixd", "nixd", &[], &["Nix"], &["flake.nix"]),
    server("nil", "nil", &[], &["Nix"], &["flake.nix"]),
    server(
        "neocmakelsp",
        "neocmakelsp",
        &["stdio"],
        &["CMake"],
        &["CMakePresets.json"],
    ),
    server(
        "cmake-language-server",
        "cmake-language-server",
        &[],
        &["CMake"],
        &["CMakePresets.json"],
    ),
];

/// Servers that run beside a file's own server.
pub const BESIDE: &[ServerSpec] = &[
    ServerSpec {
        id: "eslint",
        program: "vscode-eslint-language-server",
        args: &["--stdio"],
        languages: &["JavaScript", "TypeScript", "TSX", "Vue", "Svelte", "Astro"],
        root_markers: ESLINT_SETTINGS,
        role: Role::Helper("eslint"),
    },
    ServerSpec {
        id: "tailwindcss",
        program: "tailwindcss-language-server",
        args: &["--stdio"],
        languages: &[
            "HTML",
            "CSS",
            "SCSS",
            "Less",
            "JavaScript",
            "TypeScript",
            "TSX",
            "Vue",
            "Svelte",
            "Astro",
            "PHP",
            "Handlebars",
        ],
        root_markers: &[
            "tailwind.config.js",
            "tailwind.config.cjs",
            "tailwind.config.mjs",
            "tailwind.config.ts",
        ],
        role: Role::Helper("tailwindcss"),
    },
    ServerSpec {
        id: vue::TYPESCRIPT,
        program: "typescript-language-server",
        args: &["--stdio"],
        languages: &["Vue"],
        root_markers: &[],
        role: Role::Symbols,
    },
];

/// The files ESLint reads its settings from.
const ESLINT_SETTINGS: &[&str] = &[
    "eslint.config.js",
    "eslint.config.mjs",
    "eslint.config.cjs",
    "eslint.config.ts",
    "eslint.config.mts",
    "eslint.config.cts",
    ".eslintrc",
    ".eslintrc.js",
    ".eslintrc.cjs",
    ".eslintrc.json",
    ".eslintrc.yml",
    ".eslintrc.yaml",
];

/// Largest package.json that is read.
const MAX_PACKAGE_JSON: u64 = 4 * 1024 * 1024;

/// The servers that can serve `language`, most preferred first.
pub fn servers_for(language: &str) -> impl Iterator<Item = &'static ServerSpec> + '_ {
    SERVERS
        .iter()
        .filter(move |s| s.languages.contains(&language))
}

/// The servers that can run beside the one of `language`.
pub fn beside(language: &str) -> impl Iterator<Item = &'static ServerSpec> + '_ {
    BESIDE
        .iter()
        .filter(move |s| s.languages.contains(&language))
}

pub fn server_by_id(id: &str) -> Option<&'static ServerSpec> {
    SERVERS.iter().chain(BESIDE).find(|s| s.id == id)
}

impl ServerSpec {
    /// Whether the project of `file` uses what this server is for: one of its settings
    /// files, or its package named in a package.json, in a folder from the file's up to
    /// `folder`. Reads files: call it off the UI thread.
    pub fn is_used(&self, file: &Path, folder: &Path) -> bool {
        let Role::Helper(package) = self.role else {
            return true;
        };
        (file.ancestors().skip(1))
            .take_while(|dir| dir.starts_with(folder))
            .take(64)
            .any(|dir| {
                (self.root_markers.iter()).any(|marker| dir.join(marker).is_file())
                    || needs_package(&dir.join("package.json"), package)
            })
    }

    /// Whether a change of `path` changes what the server does.
    pub fn is_settings_file(&self, path: &Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        matches!(self.role, Role::Helper(_))
            && (name == "package.json" || self.root_markers.contains(&name))
    }
}

fn needs_package(manifest: &Path, package: &str) -> bool {
    use std::io::Read as _;
    let read = || -> Option<serde_json::Value> {
        let mut text = String::new();
        let file = std::fs::File::open(manifest).ok()?;
        file.take(MAX_PACKAGE_JSON).read_to_string(&mut text).ok()?;
        serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
    };
    read().is_some_and(|manifest| {
        ["dependencies", "devDependencies", "peerDependencies"]
            .iter()
            .any(|kind| manifest[kind].get(package).is_some())
    })
}

/// Names and identifiers of the languages that plugins brought.
static ADDED: RwLock<Vec<(String, &'static str)>> = RwLock::new(Vec::new());

/// Replaces the names and identifiers that [`language_id`] knows besides the built-in ones.
pub fn set_added_languages(languages: Vec<(String, String)>) {
    let mut added = ADDED.write().unwrap_or_else(|e| e.into_inner());
    let known: Vec<_> = added.iter().map(|(_, id)| *id).collect();
    *added = (languages.into_iter())
        .map(|(name, id)| {
            // A few bytes, kept as long as the program, like the built-in ones.
            let same = known.iter().copied().find(|known| *known == id);
            (name, same.unwrap_or_else(|| Box::leak(id.into_boxed_str())))
        })
        .collect();
}

fn added_language_id(language: &str) -> Option<&'static str> {
    let added = ADDED.read().unwrap_or_else(|e| e.into_inner());
    let (_, id) = added.iter().find(|(name, _)| name == language)?;
    Some(*id)
}

/// The protocol's language identifier for one of the editor's language names.
pub fn language_id(language: &str) -> Option<&'static str> {
    Some(match language {
        "Ada" => "ada",
        "Assembly" => "asm",
        "Astro" => "astro",
        "AWK" => "awk",
        "Batch" => "bat",
        "C" => "c",
        "C#" => "csharp",
        "C++" => "cpp",
        "Clojure" => "clojure",
        "CMake" => "cmake",
        "COBOL" => "cobol",
        "CoffeeScript" => "coffeescript",
        "Crystal" => "crystal",
        "CSS" => "css",
        "D" => "d",
        "Dart" => "dart",
        "Diff" => "diff",
        "Dockerfile" => "dockerfile",
        "Elixir" => "elixir",
        "Elm" => "elm",
        "Erlang" => "erlang",
        "F#" => "fsharp",
        "Fortran" => "fortran",
        "Gleam" => "gleam",
        "Go" => "go",
        "GraphQL" => "graphql",
        "Groovy" => "groovy",
        "Handlebars" => "handlebars",
        "Haskell" => "haskell",
        "HTML" => "html",
        "INI" => "ini",
        "Java" => "java",
        "JavaScript" => "javascript",
        "JSON" => "json",
        "Julia" => "julia",
        "Kotlin" => "kotlin",
        "LaTeX" => "latex",
        "Less" => "less",
        "Lisp" => "lisp",
        "Lua" => "lua",
        "Makefile" => "makefile",
        "Markdown" => "markdown",
        "MATLAB" => "matlab",
        "Nim" => "nim",
        "Nix" => "nix",
        "Objective-C" => "objective-c",
        "Objective-C++" => "objective-cpp",
        "OCaml" => "ocaml",
        "Odin" => "odin",
        "Pascal" => "pascal",
        "Perl" => "perl",
        "PHP" => "php",
        "PowerShell" => "powershell",
        "Prisma" => "prisma",
        "Properties" => "properties",
        "Protocol Buffers" => "proto",
        "Pug" => "jade",
        "Python" => "python",
        "R" => "r",
        "Razor" => "razor",
        "ReScript" => "rescript",
        "reStructuredText" => "restructuredtext",
        "Ruby" => "ruby",
        "Rust" => "rust",
        "Scala" => "scala",
        "SCSS" => "scss",
        "Shader" => "glsl",
        "Shell" => "shellscript",
        "Solidity" => "solidity",
        "SQL" => "sql",
        "Stylus" => "stylus",
        "Svelte" => "svelte",
        "Swift" => "swift",
        "Tcl" => "tcl",
        "Terraform" => "terraform",
        "TOML" => "toml",
        "TSX" => "typescriptreact",
        "TypeScript" => "typescript",
        "Typst" => "typst",
        "V" => "v",
        "Verilog" => "systemverilog",
        "VHDL" => "vhdl",
        "Vim Script" => "vim",
        "Visual Basic" => "vb",
        "Vue" => "vue",
        "XML" => "xml",
        "YAML" => "yaml",
        "Zig" => "zig",
        _ => return added_language_id(language),
    })
}

/// Whether `text` (from settings) means the editor's `language`: its name, its
/// protocol identifier, or another identifier VS Code uses for it.
pub fn names_language(text: &str, language: &str) -> bool {
    if text.eq_ignore_ascii_case(language) || language_id(language) == Some(text) {
        return true;
    }
    match language {
        "JSON" => matches!(text, "jsonc" | "jsonl"),
        "JavaScript" => text == "javascriptreact",
        "Pug" => text == "pug",
        "LaTeX" => matches!(text, "tex" | "bibtex"),
        "Shader" => matches!(text, "hlsl" | "wgsl" | "shaderlab"),
        "Verilog" => text == "verilog",
        "Protocol Buffers" => text == "proto3",
        "Perl" => text == "raku",
        "Terraform" => text == "hcl",
        "Lisp" => matches!(text, "scheme" | "racket" | "elisp"),
        _ => false,
    }
}

/// The folder a server for `file` should treat as its root.
///
/// Inside the open folder (`boundary`) it is the outermost folder holding one of
/// `markers`, up to the open folder itself, so all the crates of one Cargo workspace
/// or packages of one monorepo share a single server; with no marker, the open folder.
/// Outside it, the nearest folder holding a marker, or the file's own folder.
pub fn find_root(file: &Path, markers: &[&str], boundary: Option<&Path>) -> Option<PathBuf> {
    let dir = file.parent()?;
    let has_marker = |d: &Path| markers.iter().any(|m| d.join(m).exists());
    if let Some(boundary) = boundary.filter(|b| dir.starts_with(b)) {
        let outermost = dir
            .ancestors()
            .take_while(|a| a.starts_with(boundary))
            .filter(|a| has_marker(a))
            .last();
        return Some(outermost.unwrap_or(boundary).to_path_buf());
    }
    // Bounded climb; real paths are far shallower.
    let nearest = dir.ancestors().take(64).find(|a| has_marker(a));
    Some(nearest.unwrap_or(dir).to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_maps_to_an_id_and_ids_are_unique() {
        for spec in SERVERS.iter().chain(BESIDE) {
            for language in spec.languages {
                assert!(language_id(language).is_some(), "{language}");
            }
            assert_eq!(server_by_id(spec.id), Some(spec));
        }
        assert_eq!(servers_for("Rust").next().unwrap().id, "rust-analyzer");
        assert_eq!(servers_for("Plain Text").count(), 0);
    }

    #[test]
    fn a_server_beside_another_is_for_projects_that_use_it() {
        let base = std::env::temp_dir().join(format!("lsp-beside-{}", std::process::id()));
        let project = base.join("project");
        let app = project.join("apps").join("web").join("src");
        std::fs::create_dir_all(&app).unwrap();
        let file = app.join("a.ts");
        let eslint = server_by_id("eslint").unwrap();
        let tailwind = server_by_id("tailwindcss").unwrap();
        // What is above the open folder is not the project's.
        std::fs::write(base.join("eslint.config.js"), "").unwrap();
        assert!(!eslint.is_used(&file, &project));
        let manifest = project.join("package.json");
        std::fs::write(&manifest, "{ not json").unwrap();
        assert!(!eslint.is_used(&file, &project));
        std::fs::write(
            &manifest,
            r#"{"devDependencies":{"eslint":"^10"},"name":"tailwindcss"}"#,
        )
        .unwrap();
        assert!(eslint.is_used(&file, &project) && !tailwind.is_used(&file, &project));
        std::fs::write(app.join("tailwind.config.ts"), "").unwrap();
        assert!(tailwind.is_used(&file, &project));
        assert!(!eslint.is_used(&base.join("other.ts"), &project));

        assert!(eslint.is_settings_file(&manifest));
        assert!(eslint.is_settings_file(&base.join("eslint.config.js")));
        assert!(!eslint.is_settings_file(&file));
        assert!(!server_by_id("tsgo").unwrap().is_settings_file(&manifest));
        assert_eq!(beside("Rust").count(), 0);
        assert!(servers_for("CSS").all(|s| s.role == Role::Own));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn roots_are_the_nearest_marker_within_the_open_folder() {
        let base = std::env::temp_dir().join(format!("lsp-root-{}", std::process::id()));
        let member = base.join("ws").join("crates").join("a").join("src");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(
            base.join("ws").join("crates").join("a").join("Cargo.toml"),
            "",
        )
        .unwrap();
        let file = member.join("lib.rs");
        let markers = &["Cargo.toml"];
        assert_eq!(
            find_root(&file, markers, Some(&base.join("ws"))),
            Some(base.join("ws").join("crates").join("a"))
        );
        // A workspace Cargo.toml above it wins: one server for the whole workspace.
        std::fs::write(base.join("ws").join("Cargo.toml"), "").unwrap();
        assert_eq!(
            find_root(&file, markers, Some(&base.join("ws"))),
            Some(base.join("ws"))
        );
        // Outside the open folder: the nearest marker.
        assert_eq!(
            find_root(&file, markers, None),
            Some(base.join("ws").join("crates").join("a"))
        );
        std::fs::remove_file(base.join("ws").join("Cargo.toml")).unwrap();
        // No marker below the open folder: the open folder.
        let loose = base.join("ws").join("notes").join("x.rs");
        std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
        assert_eq!(
            find_root(&loose, markers, Some(&base.join("ws"))),
            Some(base.join("ws"))
        );
        // Outside any open folder and no marker: the file's own folder.
        let lone = base.join("lone").join("x.rs");
        std::fs::create_dir_all(lone.parent().unwrap()).unwrap();
        assert_eq!(find_root(&lone, markers, None), Some(base.join("lone")));
        std::fs::remove_dir_all(&base).ok();
    }
}
