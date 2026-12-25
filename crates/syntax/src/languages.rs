//! The languages the editor knows: their names, the files they cover, how they write
//! comments, and their tree-sitter grammars.
//!
//! Finding a file's language is a lookup in a static table. Compiling its highlight
//! rules is not free (from under a millisecond to a fifth of a second, by grammar), so
//! it is a separate step, [`LanguageDef::load`], for a background thread; what it
//! makes is kept and shared by every document.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use tree_sitter::{Language, Query};

use crate::CommentTokens;
use crate::lexical::{self, CAPTURES, Lexer, Lexicon, Span};

/// A language's compiled grammar and highlight rules.
pub struct LanguageConfig {
    pub name: &'static str,
    pub(crate) rules: Rules,
    /// The rules' own capture numbers as places in [`CAPTURE_NAMES`].
    captures: Vec<u32>,
}

pub(crate) enum Rules {
    Grammar { language: Language, query: Query },
    Words(Lexer),
}

/// The names of the highlight captures of every language compiled so far: only grows, and
/// only by names in our own rules.
static CAPTURE_NAMES: RwLock<Vec<&'static str>> = RwLock::new(Vec::new());

/// The names that the numbers of [`crate::Syntax::highlights`] stand for, in order. More
/// come when another language is compiled.
pub fn capture_names() -> Vec<&'static str> {
    (CAPTURE_NAMES.read().unwrap_or_else(|e| e.into_inner())).clone()
}

/// How many [`capture_names`] has.
pub fn capture_count() -> usize {
    (CAPTURE_NAMES.read().unwrap_or_else(|e| e.into_inner())).len()
}

impl LanguageConfig {
    fn new(name: &'static str, rules: Rules) -> Arc<Self> {
        let own = match &rules {
            Rules::Grammar { query, .. } => query.capture_names(),
            Rules::Words(_) => CAPTURES,
        };
        let mut names = CAPTURE_NAMES.write().unwrap_or_else(|e| e.into_inner());
        let captures = (own.iter())
            .map(|own| {
                let at = names.iter().position(|name| name == own);
                at.unwrap_or_else(|| {
                    names.push(Box::leak(own.to_string().into_boxed_str()));
                    names.len() - 1
                }) as u32
            })
            .collect();
        drop(names);
        Arc::new(Self {
            name,
            rules,
            captures,
        })
    }

    /// The place in [`capture_names`] of the rules' own capture number.
    pub(crate) fn capture(&self, own: u32) -> u32 {
        self.captures.get(own as usize).copied().unwrap_or(u32::MAX)
    }
}

/// Where a language's highlighting comes from.
enum Source {
    /// A tree-sitter grammar and its highlight rules.
    Grammar(fn() -> (Language, String)),
    /// A word list (see [`lexical`]).
    Words(&'static Lexicon),
}

/// One language.
pub struct LanguageDef {
    /// Shown to the user, and the key for language servers.
    pub name: &'static str,
    /// Lower case, without the dot.
    pub extensions: &'static [&'static str],
    /// Whole file names, lower case.
    files: &'static [&'static str],
    pub comments: CommentTokens,
    /// Brackets and quotes that close themselves, when a plugin names them; built-in
    /// languages leave it to [`auto_pairs`].
    pairs: Option<&'static [(char, char)]>,
    source: Source,
    /// `None` inside records rules that failed to compile, so they are not retried.
    config: OnceLock<Option<Arc<LanguageConfig>>>,
}

impl LanguageDef {
    /// A file name for each extension and whole name this language claims.
    #[cfg(test)]
    pub(crate) fn example_files(&self) -> Vec<String> {
        let by_extension = self.extensions.iter().map(|e| format!("file.{e}"));
        let whole = self.files.iter().map(|f| f.to_string());
        by_extension.chain(whole).collect()
    }

    /// The compiled language, if [`LanguageDef::load`] has finished. Never waits.
    pub fn loaded(&self) -> Option<Arc<LanguageConfig>> {
        self.config.get().cloned().flatten()
    }

    /// Whether [`LanguageDef::load`] is still to run.
    pub fn needs_loading(&self) -> bool {
        self.config.get().is_none()
    }

    /// Compiles the language, once. Blocking: run it on a background thread.
    pub fn load(&self) -> Option<Arc<LanguageConfig>> {
        self.config
            .get_or_init(|| {
                let grammar = match &self.source {
                    Source::Grammar(grammar) => grammar,
                    Source::Words(lexicon) => {
                        let rules = Rules::Words(Lexer::new(lexicon));
                        return Some(LanguageConfig::new(self.name, rules));
                    }
                };
                let (language, rules) = grammar();
                let rules = portable_rules(&rules);
                match Query::new(&language, &rules) {
                    Ok(query) => {
                        let rules = Rules::Grammar { language, query };
                        Some(LanguageConfig::new(self.name, rules))
                    }
                    Err(err) => {
                        let name = self.name;
                        eprintln!("Knurl: highlight rules for {name} failed to load: {err}");
                        None
                    }
                }
            })
            .clone()
    }
}

/// `rules` with Neovim's `#lua-match?` conditions, which tree-sitter itself skips (the
/// rule would then match everything), turned into the regular `#match?`.
fn portable_rules(rules: &str) -> String {
    let mut out = String::with_capacity(rules.len());
    for line in rules.split_inclusive('\n') {
        if line.contains("#lua-match?") {
            let line = line.replace("#lua-match?", "#match?");
            out.push_str(&line.replace("%u", "A-Z").replace("%d", "0-9"));
        } else {
            out.push_str(line);
        }
    }
    out
}

/// The language called `name`.
pub fn language_by_name(name: &str) -> Option<&'static LanguageDef> {
    all_languages().find(|l| l.name == name)
}

/// The built-in languages, and then those of plugins.
pub fn all_languages() -> impl Iterator<Item = &'static LanguageDef> {
    LANGUAGES.iter().chain(added())
}

fn added() -> Vec<&'static LanguageDef> {
    ADDED.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The languages of the plugins that are installed now.
static ADDED: RwLock<Vec<&'static LanguageDef>> = RwLock::new(Vec::new());

/// A language described from outside the editor: a word list for [`lexical`]'s scanner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddedLanguage {
    pub name: String,
    pub extensions: Vec<String>,
    pub files: Vec<String>,
    pub line_comments: Vec<String>,
    pub block_comments: Vec<(String, String)>,
    pub strings: Vec<AddedString>,
    pub keywords: Vec<String>,
    pub constants: Vec<String>,
    pub ignore_case: bool,
    pub word: String,
    pub capital_types: bool,
    /// Brackets and quotes that close themselves; empty for the usual ones.
    pub pairs: Vec<(char, char)>,
}

/// Most pairs a plugin's language may name.
pub const MAX_PAIRS: usize = 16;

/// The brackets and quotes that close themselves in `language` (`None`: plain text), as
/// the languages' own conventions have them: Rust's `'a` and Lisp's `'x` are no quotes,
/// JavaScript's and Go's backticks are.
pub fn auto_pairs(language: Option<&LanguageDef>) -> &'static [(char, char)] {
    const BRACKETS: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}')];
    const USUAL: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\'')];
    const NO_SINGLE: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"')];
    const BACKTICKS: &[(char, char)] = &[
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
    ];
    let Some(language) = language else {
        return BRACKETS;
    };
    if let Some(pairs) = language.pairs {
        return pairs;
    }
    // Prose: an apostrophe is far more likely than a quoted string.
    const PROSE: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('`', '`')];
    match language.name {
        // ' starts a lifetime, a type variable or a quoted form, not a string.
        "Rust" | "OCaml" | "Elm" | "Haskell" | "F#" | "Clojure" | "Lisp" => NO_SINGLE,
        "JavaScript" | "TypeScript" | "TSX" | "Go" | "Svelte" | "Vue" | "Astro" | "Shell"
        | "Kotlin" | "Scala" | "CoffeeScript" => BACKTICKS,
        "Markdown" => PROSE,
        "Plain Text" | "LaTeX" | "Typst" | "Diff" => BRACKETS,
        _ => USUAL,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedString {
    pub open: String,
    pub close: String,
    pub escape: Option<char>,
    pub lines: bool,
}

impl AddedLanguage {
    /// Makes it last as long as the program, as the built-in ones do. It is a few
    /// kilobytes, once for each description ever seen (see [`set_added_languages`]).
    fn leak(&self) -> &'static LanguageDef {
        fn text(text: &str) -> &'static str {
            Box::leak(text.to_owned().into_boxed_str())
        }
        fn list<T>(list: impl Iterator<Item = T>) -> &'static [T] {
            Box::leak(list.collect())
        }
        // An empty mark would be found everywhere, without end. What is open at the start
        // of a line is one number for block comments and strings together, up to 255.
        let marked = |open: &str, close: &str| !open.is_empty() && !close.is_empty();
        let lower = |l: &[String]| list(l.iter().map(|s| text(&s.to_lowercase())));
        let line_comments =
            list((self.line_comments.iter().filter(|c| !c.is_empty())).map(|c| text(c)));
        let block_comments = list(
            (self.block_comments.iter())
                .filter(|(open, close)| marked(open, close))
                .take(100)
                .map(|(open, close)| Span {
                    open: text(open),
                    close: text(close),
                    escape: None,
                    lines: true,
                }),
        );
        let strings = list(
            (self.strings.iter())
                .filter(|s| marked(&s.open, &s.close))
                .take(100)
                .map(|s| Span {
                    open: text(&s.open),
                    close: text(&s.close),
                    escape: s.escape,
                    lines: s.lines,
                }),
        );
        let words = |words: &[String]| match self.ignore_case {
            true => text(&words.join(" ").to_ascii_lowercase()),
            false => text(&words.join(" ")),
        };
        let lexicon = Box::leak(Box::new(Lexicon {
            line_comments,
            block_comments,
            strings,
            keywords: words(&self.keywords),
            constants: words(&self.constants),
            ignore_case: self.ignore_case,
            word: text(&self.word),
            capital_types: self.capital_types,
        }));
        Box::leak(Box::new(LanguageDef {
            name: text(&self.name),
            extensions: lower(&self.extensions),
            files: lower(&self.files),
            comments: CommentTokens {
                line: line_comments.first().map(|c| c.trim()),
                block: block_comments.first().map(|b| (b.open, b.close)),
            },
            pairs: (!self.pairs.is_empty())
                .then(|| list(self.pairs.iter().copied().take(MAX_PAIRS))),
            source: Source::Words(lexicon),
            config: OnceLock::new(),
        }))
    }
}

/// Replaces the languages that come from outside. One with the name of a built-in language
/// or of one before it is left out, and a built-in language keeps its files. Gives whether
/// anything changed.
pub fn set_added_languages(languages: &[AddedLanguage]) -> bool {
    /// Every description made so far: documents may still use one that was removed, and
    /// installing it again must not take memory again.
    static MADE: Mutex<Vec<(AddedLanguage, &'static LanguageDef)>> = Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let mut now: Vec<&'static LanguageDef> = Vec::with_capacity(languages.len());
    for language in languages {
        let taken = |l: &LanguageDef| l.name.eq_ignore_ascii_case(&language.name);
        if LANGUAGES.iter().any(taken) || now.iter().any(|l| taken(l)) {
            continue;
        }
        now.push(match made.iter().find(|(known, _)| known == language) {
            Some((_, def)) => def,
            None => {
                let def = language.leak();
                made.push((language.clone(), def));
                def
            }
        });
    }
    let mut added = ADDED.write().unwrap_or_else(|e| e.into_inner());
    let same =
        added.len() == now.len() && added.iter().zip(&now).all(|(a, b)| std::ptr::eq(*a, *b));
    *added = now;
    !same
}

/// The language that `tag`, in lower case, stands for after a Markdown fence or in a `lang`
/// attribute: its name, an extension of its files, or another common name.
pub(crate) fn language_by_tag(tag: &str) -> Option<&'static LanguageDef> {
    let tag = match tag {
        "" => return None,
        "console" | "shellsession" | "shell-session" | "sh-session" => "sh",
        "csharp" => "cs",
        "fsharp" => "fs",
        "golang" => "go",
        "html5" => "html",
        "jsonc" | "json5" => "json",
        "node" => "js",
        "objective-c" | "objectivec" => "m",
        "postcss" => "css",
        "ps" | "pwsh" => "ps1",
        "py3" | "python3" => "py",
        "docker" => "dockerfile",
        "make" => "makefile",
        tag => tag,
    };
    all_languages()
        .find(|l| l.name.eq_ignore_ascii_case(tag))
        .or_else(|| all_languages().find(|l| l.extensions.contains(&tag)))
}

/// File names the user gave a language to: patterns with "*" for any characters.
static ASSOCIATIONS: RwLock<Vec<(String, &'static LanguageDef)>> = RwLock::new(Vec::new());

/// Most associations kept.
pub const MAX_ASSOCIATIONS: usize = 200;

/// Replaces the user's file name patterns, which win over the built-in names. A
/// longer (more specific) pattern wins over a shorter one.
pub fn set_file_associations(mut list: Vec<(String, &'static LanguageDef)>) {
    list.truncate(MAX_ASSOCIATIONS);
    for (pattern, _) in &mut list {
        pattern.make_ascii_lowercase();
    }
    list.sort_by_key(|(pattern, _)| std::cmp::Reverse(pattern.len()));
    *ASSOCIATIONS.write().unwrap_or_else(|e| e.into_inner()) = list;
}

/// Whether `name` fits `pattern`, where each "*" stands for any characters.
fn matches_pattern(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(mut rest) = name.strip_prefix(parts.next().unwrap_or("")) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    // The earliest place for each part leaves the most room for the ones after it.
    for part in parts {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// The language the user's associations give the file at `path`, if one matches.
pub fn associated_language(path: &Path) -> Option<&'static LanguageDef> {
    let list = ASSOCIATIONS.read().unwrap_or_else(|e| e.into_inner());
    if list.is_empty() {
        return None;
    }
    let file = path.file_name()?.to_str()?.to_ascii_lowercase();
    let (_, language) = list
        .iter()
        .find(|(pattern, _)| matches_pattern(pattern, &file))?;
    Some(*language)
}

/// The language of the file at `path`, by its name alone: the user's associations
/// first, then whole names ("CMakeLists.txt" is not plain text), then the extension.
pub fn language_for_path(path: &Path) -> Option<&'static LanguageDef> {
    if let Some(associated) = associated_language(path) {
        return Some(associated);
    }
    let file = path.file_name()?.to_str()?.to_ascii_lowercase();
    if let Some(language) = all_languages().find(|l| l.files.contains(&file.as_str())) {
        return Some(language);
    }
    // Dockerfile.dev, Dockerfile.prod...
    if file.starts_with("dockerfile.") {
        return language_by_name("Dockerfile");
    }
    let ext = Path::new(&file).extension()?.to_str()?;
    all_languages().find(|l| l.extensions.contains(&ext))
}

const C_LIKE: CommentTokens = CommentTokens {
    line: Some("//"),
    block: Some(("/*", "*/")),
};
const ML: CommentTokens = CommentTokens {
    line: None,
    block: Some(("(*", "*)")),
};
const HASH: CommentTokens = line("#");
const MARKUP: CommentTokens = CommentTokens {
    line: None,
    block: Some(("<!--", "-->")),
};
const CSS: CommentTokens = CommentTokens {
    line: None,
    block: Some(("/*", "*/")),
};

const fn line(token: &'static str) -> CommentTokens {
    CommentTokens {
        line: Some(token),
        block: None,
    }
}

const fn dashes(open: &'static str, close: &'static str) -> CommentTokens {
    CommentTokens {
        line: Some("--"),
        block: Some((open, close)),
    }
}

const fn language(
    name: &'static str,
    extensions: &'static [&'static str],
    files: &'static [&'static str],
    comments: CommentTokens,
    grammar: fn() -> (Language, String),
) -> LanguageDef {
    LanguageDef {
        name,
        extensions,
        files,
        comments,
        pairs: None,
        source: Source::Grammar(grammar),
        config: OnceLock::new(),
    }
}

/// A language colored by its word list, which also says how it writes comments.
const fn words(
    name: &'static str,
    extensions: &'static [&'static str],
    files: &'static [&'static str],
    comments: CommentTokens,
    lexicon: &'static Lexicon,
) -> LanguageDef {
    LanguageDef {
        name,
        extensions,
        files,
        comments,
        pairs: None,
        source: Source::Words(lexicon),
        config: OnceLock::new(),
    }
}

/// A grammar whose crate names its parts the usual way.
macro_rules! grammar {
    ($krate:ident) => {
        || {
            (
                $krate::LANGUAGE.into(),
                $krate::HIGHLIGHTS_QUERY.to_string(),
            )
        }
    };
    ($krate:ident, $query:ident) => {
        || ($krate::LANGUAGE.into(), $krate::$query.to_string())
    };
}

/// Every language, by name, in the order a picker lists them.
pub static LANGUAGES: [LanguageDef; 88] = [
    words("Ada", &["adb", "ads"], &[], line("--"), &lexical::ADA),
    words(
        "Assembly",
        &["asm", "s", "nasm"],
        &[],
        line(";"),
        &lexical::ASSEMBLY,
    ),
    language("Astro", &["astro"], &[], MARKUP, html),
    words("AWK", &["awk"], &[], HASH, &lexical::AWK),
    language(
        "Batch",
        &["bat", "cmd"],
        &[],
        line("REM"),
        grammar!(tree_sitter_batch),
    ),
    language(
        "C",
        &["c", "h"],
        &[],
        C_LIKE,
        grammar!(tree_sitter_c, HIGHLIGHT_QUERY),
    ),
    language(
        "C#",
        &["cs", "csx"],
        &[],
        C_LIKE,
        grammar!(tree_sitter_c_sharp),
    ),
    language(
        "C++",
        &[
            "cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++", "ipp", "ino", "cu", "cuh", "cppm",
        ],
        &[],
        C_LIKE,
        || {
            (
                tree_sitter_cpp::LANGUAGE.into(),
                // Extends C's grammar, whose rules come first.
                [
                    tree_sitter_c::HIGHLIGHT_QUERY,
                    tree_sitter_cpp::HIGHLIGHT_QUERY,
                ]
                .join("\n"),
            )
        },
    ),
    language(
        "Clojure",
        &["clj", "cljs", "cljc", "edn"],
        &[],
        line(";"),
        grammar!(tree_sitter_clojure_orchard),
    ),
    language(
        "CMake",
        &["cmake"],
        &["cmakelists.txt"],
        HASH,
        grammar!(tree_sitter_cmake),
    ),
    words(
        "COBOL",
        &["cob", "cbl", "cpy"],
        &[],
        line("*>"),
        &lexical::COBOL,
    ),
    words(
        "CoffeeScript",
        &["coffee", "cson"],
        &["cakefile"],
        HASH,
        &lexical::COFFEESCRIPT,
    ),
    words("Crystal", &["cr"], &[], HASH, &lexical::CRYSTAL),
    language("CSS", &["css"], &[], CSS, css),
    words("D", &["d", "di"], &[], C_LIKE, &lexical::D),
    language("Dart", &["dart"], &[], C_LIKE, grammar!(tree_sitter_dart)),
    language(
        "Diff",
        &["diff", "patch"],
        &[],
        HASH,
        grammar!(tree_sitter_diff),
    ),
    language(
        "Dockerfile",
        &["dockerfile", "containerfile"],
        &["dockerfile", "containerfile"],
        HASH,
        grammar!(tree_sitter_containerfile),
    ),
    language(
        "Elixir",
        &["ex", "exs"],
        &["mix.lock"],
        HASH,
        grammar!(tree_sitter_elixir),
    ),
    words("Elm", &["elm"], &[], dashes("{-", "-}"), &lexical::ELM),
    language(
        "Erlang",
        &["erl", "hrl"],
        &["rebar.config"],
        line("%"),
        grammar!(tree_sitter_erlang),
    ),
    words(
        "F#",
        &["fs", "fsi", "fsx"],
        &[],
        CommentTokens {
            line: Some("//"),
            block: Some(("(*", "*)")),
        },
        &lexical::FSHARP,
    ),
    words(
        "Fortran",
        &["f90", "f95", "f03", "f08", "f", "for"],
        &[],
        line("!"),
        &lexical::FORTRAN,
    ),
    words("Gleam", &["gleam"], &[], line("//"), &lexical::GLEAM),
    language("Go", &["go"], &[], C_LIKE, || {
        (
            tree_sitter_go::LANGUAGE.into(),
            [
                tree_sitter_go::HIGHLIGHTS_QUERY,
                include_str!("../queries/go.scm"),
            ]
            .join("\n"),
        )
    }),
    language("GraphQL", &["graphql", "gql"], &[], HASH, || {
        (
            tree_sitter_graphql::LANGUAGE.into(),
            include_str!("../queries/graphql.scm").into(),
        )
    }),
    language(
        "Groovy",
        &["groovy", "gradle", "gvy"],
        &["jenkinsfile"],
        C_LIKE,
        || {
            (
                tree_sitter_groovy::LANGUAGE.into(),
                include_str!("../queries/groovy.scm").into(),
            )
        },
    ),
    language(
        "Handlebars",
        &[
            "hbs",
            "handlebars",
            "mustache",
            "ejs",
            "twig",
            "njk",
            "jinja",
        ],
        &[],
        MARKUP,
        html,
    ),
    language(
        "Haskell",
        &["hs"],
        &[],
        dashes("{-", "-}"),
        grammar!(tree_sitter_haskell),
    ),
    language("HTML", &["html", "htm", "xhtml"], &[], MARKUP, html),
    language(
        "INI",
        &["ini", "cfg", "conf", "desktop"],
        &[
            ".editorconfig",
            ".gitconfig",
            ".gitmodules",
            ".npmrc",
            ".yarnrc",
        ],
        line(";"),
        grammar!(tree_sitter_ini),
    ),
    language("Java", &["java"], &[], C_LIKE, grammar!(tree_sitter_java)),
    language(
        "JavaScript",
        &["js", "mjs", "cjs", "jsx"],
        &[],
        C_LIKE,
        || {
            use tree_sitter_javascript as js;
            (
                js::LANGUAGE.into(),
                [js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY].join("\n"),
            )
        },
    ),
    language(
        "JSON",
        &[
            "json",
            "jsonc",
            "json5",
            "arb",
            "webmanifest",
            "geojson",
            "ipynb",
        ],
        &["composer.lock", ".babelrc", ".eslintrc", ".prettierrc"],
        C_LIKE,
        grammar!(tree_sitter_json),
    ),
    words(
        "Julia",
        &["jl"],
        &[],
        CommentTokens {
            line: Some("#"),
            block: Some(("#=", "=#")),
        },
        &lexical::JULIA,
    ),
    language(
        "Kotlin",
        &["kt", "kts"],
        &[],
        C_LIKE,
        grammar!(tree_sitter_kotlin_sg),
    ),
    words(
        "LaTeX",
        &["tex", "sty", "cls", "bib"],
        &[],
        line("%"),
        &lexical::LATEX,
    ),
    language("Less", &["less"], &[], C_LIKE, css),
    words(
        "Lisp",
        &["lisp", "lsp", "cl", "el", "scm", "ss", "rkt", "fnl"],
        &[".emacs"],
        CommentTokens {
            line: Some(";"),
            block: Some(("#|", "|#")),
        },
        &lexical::LISP,
    ),
    language(
        "Lua",
        &["lua"],
        &[],
        dashes("--[[", "]]"),
        grammar!(tree_sitter_lua),
    ),
    language(
        "Makefile",
        &["mk", "mak", "make"],
        &["makefile", "gnumakefile"],
        HASH,
        grammar!(tree_sitter_make),
    ),
    language(
        "Markdown",
        &["md", "markdown", "mdx"],
        &[],
        MARKUP,
        grammar!(tree_sitter_md, HIGHLIGHT_QUERY_BLOCK),
    ),
    words("MATLAB", &["mlx"], &[], line("%"), &lexical::MATLAB),
    words(
        "Nim",
        &["nim", "nims", "nimble"],
        &[],
        CommentTokens {
            line: Some("#"),
            block: Some(("#[", "]#")),
        },
        &lexical::NIM,
    ),
    language("Nix", &["nix"], &[], HASH, grammar!(tree_sitter_nix)),
    words("Objective-C", &["m"], &[], C_LIKE, &lexical::OBJECTIVE_C),
    words("Objective-C++", &["mm"], &[], C_LIKE, &lexical::OBJECTIVE_C),
    words("OCaml", &["ml", "mli"], &[], ML, &lexical::OCAML),
    words("Odin", &["odin"], &[], C_LIKE, &lexical::ODIN),
    words(
        "Pascal",
        &["pas", "dpr", "lpr", "pp"],
        &[],
        CommentTokens {
            line: Some("//"),
            block: Some(("{", "}")),
        },
        &lexical::PASCAL,
    ),
    words(
        "Perl",
        &["pl", "pm", "t", "raku"],
        &[],
        HASH,
        &lexical::PERL,
    ),
    language("PHP", &["php", "phtml", "php8"], &[], C_LIKE, || {
        (
            tree_sitter_php::LANGUAGE_PHP.into(),
            tree_sitter_php::HIGHLIGHTS_QUERY.into(),
        )
    }),
    language(
        "PowerShell",
        &["ps1", "psm1", "psd1"],
        &[],
        CommentTokens {
            line: Some("#"),
            block: Some(("<#", "#>")),
        },
        grammar!(tree_sitter_powershell),
    ),
    words("Prisma", &["prisma"], &[], C_LIKE, &lexical::PRISMA),
    language(
        "Properties",
        &["properties", "env"],
        &[".env", ".env.local", ".env.example"],
        HASH,
        grammar!(tree_sitter_properties),
    ),
    language(
        "Protocol Buffers",
        &["proto"],
        &[],
        C_LIKE,
        grammar!(tree_sitter_proto),
    ),
    words("Pug", &["pug", "jade"], &[], line("//"), &lexical::PUG),
    language(
        "Python",
        &["py", "pyw", "pyi", "bzl", "star"],
        &["build.bazel", "sconstruct"],
        HASH,
        grammar!(tree_sitter_python),
    ),
    language("R", &["r"], &[".rprofile"], HASH, grammar!(tree_sitter_r)),
    language("Razor", &["cshtml", "razor", "aspx"], &[], MARKUP, html),
    words(
        "ReScript",
        &["res", "resi", "re", "rei"],
        &[],
        C_LIKE,
        &lexical::REASON,
    ),
    words(
        "reStructuredText",
        &["rst"],
        &[],
        line(".."),
        &lexical::RESTRUCTURED_TEXT,
    ),
    language(
        "Ruby",
        &["rb", "rake", "gemspec", "podspec", "ru"],
        // Podfile, Fastfile and Appfile: iOS and Android app projects.
        &[
            "gemfile",
            "rakefile",
            "podfile",
            "fastfile",
            "appfile",
            "vagrantfile",
            "brewfile",
        ],
        HASH,
        grammar!(tree_sitter_ruby),
    ),
    language("Rust", &["rs"], &[], C_LIKE, grammar!(tree_sitter_rust)),
    language(
        "Scala",
        &["scala", "sc", "sbt"],
        &[],
        C_LIKE,
        grammar!(tree_sitter_scala),
    ),
    language("SCSS", &["scss"], &[], C_LIKE, css),
    words(
        "Shader",
        &[
            "glsl", "vert", "frag", "geom", "comp", "tesc", "tese", "hlsl", "fx", "cginc",
            "shader", "metal", "wgsl",
        ],
        &[],
        C_LIKE,
        &lexical::SHADER,
    ),
    language(
        "Shell",
        &["sh", "bash", "zsh"],
        &[
            ".bashrc",
            ".bash_profile",
            ".profile",
            ".zshrc",
            ".zprofile",
            "gradlew",
            "pkgbuild",
        ],
        HASH,
        grammar!(tree_sitter_bash, HIGHLIGHT_QUERY),
    ),
    words("Solidity", &["sol"], &[], C_LIKE, &lexical::SOLIDITY),
    language(
        "SQL",
        &["sql", "ddl", "dml"],
        &[],
        dashes("/*", "*/"),
        grammar!(tree_sitter_sqlite3),
    ),
    words("Stylus", &["styl"], &[], C_LIKE, &lexical::STYLUS),
    language("Svelte", &["svelte"], &[], MARKUP, || {
        (
            tree_sitter_svelte_ng::LANGUAGE.into(),
            // Extends HTML's grammar, whose rules come first.
            [
                tree_sitter_html::HIGHLIGHTS_QUERY,
                tree_sitter_svelte_ng::HIGHLIGHTS_QUERY,
            ]
            .join("\n"),
        )
    }),
    language(
        "Swift",
        &["swift"],
        &[],
        C_LIKE,
        grammar!(tree_sitter_swift),
    ),
    words("Tcl", &["tcl", "tk"], &[], HASH, &lexical::TCL),
    language(
        "Terraform",
        &["tf", "tfvars", "hcl"],
        &[".terraform.lock.hcl"],
        HASH,
        || {
            (
                tree_sitter_hcl::LANGUAGE.into(),
                include_str!("../queries/hcl.scm").into(),
            )
        },
    ),
    language(
        "TOML",
        &["toml"],
        &["cargo.lock", "poetry.lock", "uv.lock", "pipfile"],
        HASH,
        grammar!(tree_sitter_toml_ng),
    ),
    language("TSX", &["tsx"], &[], C_LIKE, || {
        use tree_sitter_javascript as js;
        (
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            [
                js::HIGHLIGHT_QUERY,
                js::JSX_HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ]
            .join("\n"),
        )
    }),
    language("TypeScript", &["ts", "mts", "cts"], &[], C_LIKE, || {
        (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            [
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ]
            .join("\n"),
        )
    }),
    words("Typst", &["typ"], &[], C_LIKE, &lexical::TYPST),
    words("V", &["v", "vv"], &[], C_LIKE, &lexical::V),
    words(
        "Verilog",
        &["sv", "svh", "vh"],
        &[],
        C_LIKE,
        &lexical::VERILOG,
    ),
    words("VHDL", &["vhd", "vhdl"], &[], line("--"), &lexical::VHDL),
    words(
        "Vim Script",
        &["vim"],
        &[".vimrc"],
        line("\""),
        &lexical::VIM,
    ),
    words(
        "Visual Basic",
        &["vb", "vbs", "bas"],
        &[],
        line("'"),
        &lexical::VISUAL_BASIC,
    ),
    language("Vue", &["vue"], &[], MARKUP, html),
    language(
        "XML",
        &[
            "xml",
            "svg",
            "xsd",
            "xsl",
            "xslt",
            "plist",
            "xaml",
            "axaml",
            "csproj",
            "fsproj",
            "vbproj",
            "props",
            "targets",
            "nuspec",
            "resx",
            "storyboard",
            "xib",
            "iml",
        ],
        &["nuget.config", "app.config", "web.config"],
        MARKUP,
        || {
            (
                tree_sitter_xml::LANGUAGE_XML.into(),
                tree_sitter_xml::XML_HIGHLIGHT_QUERY.into(),
            )
        },
    ),
    language(
        "YAML",
        &["yaml", "yml"],
        &["pubspec.lock", ".clang-format", ".clang-tidy", ".clangd"],
        HASH,
        grammar!(tree_sitter_yaml),
    ),
    language(
        "Zig",
        &["zig", "zon"],
        &[],
        line("//"),
        grammar!(tree_sitter_zig),
    ),
];

/// CSS, also used for SCSS and Less: it reads their nesting, and marks what it does
/// not know (mixins, some operators) as plain text.
fn css() -> (Language, String) {
    (
        tree_sitter_css::LANGUAGE.into(),
        [tree_sitter_css::HIGHLIGHTS_QUERY, "(js_comment) @comment"].join("\n"),
    )
}

/// HTML, also used for the languages written into it (Vue, Astro, templates).
fn html() -> (Language, String) {
    (
        tree_sitter_html::LANGUAGE.into(),
        tree_sitter_html::HIGHLIGHTS_QUERY.into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_language_closes_its_own_pairs() {
        let pairs = |name: &str| auto_pairs(language_by_name(name));
        let has = |name: &str, c: char| pairs(name).iter().any(|&(open, _)| open == c);
        // No language at all: brackets only, so prose keeps its apostrophes.
        assert!(!auto_pairs(None).iter().any(|&(open, _)| open == '"'));
        assert!(has("Python", '\'') && has("Python", '"') && !has("Python", '`'));
        // ' starts a lifetime in Rust.
        assert!(!has("Rust", '\'') && has("Rust", '"'));
        assert!(has("JavaScript", '`') && has("Go", '`') && has("Shell", '`'));
        assert!(has("Markdown", '`') && !has("Markdown", '"'));
        // Every name the table lists is a language Knurl has, so none is dead.
        for name in [
            "Rust",
            "OCaml",
            "Elm",
            "Haskell",
            "F#",
            "Clojure",
            "Lisp",
            "JavaScript",
            "TypeScript",
            "TSX",
            "Go",
            "Svelte",
            "Vue",
            "Astro",
            "Shell",
            "Kotlin",
            "Scala",
            "CoffeeScript",
            "Markdown",
            "LaTeX",
            "Typst",
            "Diff",
        ] {
            assert!(language_by_name(name).is_some(), "{name}");
        }
    }

    /// Names and files no other test uses: the list is shared by the whole program.
    #[test]
    fn languages_can_be_added_and_removed() {
        let toy = AddedLanguage {
            name: "Toy-Test".into(),
            extensions: vec!["Toy-Test".into(), "rs".into()],
            line_comments: vec![String::new(), ";; ".into()],
            block_comments: vec![(String::new(), "x".into()), ("<<".into(), ">>".into())],
            strings: vec![AddedString {
                open: "'".into(),
                close: "'".into(),
                escape: Some('^'),
                lines: false,
            }],
            keywords: vec!["Let".into()],
            ignore_case: true,
            pairs: vec![('<', '>'), ('|', '|')],
            ..AddedLanguage::default()
        };
        let rust = AddedLanguage {
            name: "rust".into(),
            extensions: vec!["other-test".into()],
            ..AddedLanguage::default()
        };
        assert!(set_added_languages(&[
            toy.clone(),
            rust.clone(),
            toy.clone()
        ]));
        assert!(!set_added_languages(&[toy.clone(), rust]));
        let find = |p: &str| language_for_path(Path::new(p)).map(|l| l.name);
        assert_eq!(find("a.TOY-test"), Some("Toy-Test"));
        assert_eq!(find("a.rs"), Some("Rust"));
        assert_eq!(find("a.other-test"), None);
        let language = language_by_name("Toy-Test").unwrap();
        assert_eq!(language.comments.line, Some(";;"));
        assert_eq!(language.comments.block, Some(("<<", ">>")));
        assert_eq!(auto_pairs(Some(language)), [('<', '>'), ('|', '|')]);
        let rope = ropey::Rope::from_str("LET a '^'' <<\n>> ;; c");
        let syntax = crate::Syntax::new(language.load().unwrap(), &rope).unwrap();
        let names = capture_names();
        let found: Vec<_> = (syntax.highlights(&rope, 0..rope.len_bytes()).into_iter())
            .map(|(range, c)| (range, names[c as usize]))
            .collect();
        let expected = [
            (0..3, "keyword"),
            (6..10, "string"),
            (11..13, "comment"),
            (14..16, "comment"),
            (17..21, "comment"),
        ];
        assert_eq!(found, expected);
        assert!(set_added_languages(&[]));
        assert_eq!(find("a.toy-test"), None);
        // Installed again, it is the same one.
        assert!(set_added_languages(&[toy]));
        assert!(std::ptr::eq(
            language,
            language_by_name("Toy-Test").unwrap()
        ));
        set_added_languages(&[]);
    }

    #[test]
    fn associations_match_names_with_wildcards() {
        for (pattern, name, fits) in [
            ("*.foo", "a.foo", true),
            ("*.foo", "a.foo.bar", false),
            ("jenkins*", "jenkins.prod", true),
            ("a*b*c", "axxbyyc", true),
            ("a*b*c", "ac", false),
            ("ab*ba", "aba", false),
            ("exact", "exact", true),
            ("exact", "exactly", false),
            ("*", "", true),
        ] {
            assert_eq!(matches_pattern(pattern, name), fits, "{pattern} {name}");
        }
        // Names no other test uses: the list is shared by the whole program.
        let python = language_by_name("Python").unwrap();
        let ruby = language_by_name("Ruby").unwrap();
        set_file_associations(vec![
            ("*.Assoc-Test".into(), python),
            ("special.assoc-test".into(), ruby),
        ]);
        let name = |p: &str| language_for_path(Path::new(p)).map(|l| l.name);
        assert_eq!(name("dir/x.ASSOC-test"), Some("Python"));
        assert_eq!(name("dir/special.assoc-test"), Some("Ruby"));
        set_file_associations(Vec::new());
        assert_eq!(name("dir/x.assoc-test"), None);
    }
}
