//! File type icons: which icon and color a file gets from its name.
//!
//! The lookup runs for every visible row of file lists, so it allocates nothing: names
//! are lowercased into a small buffer on the stack and searched in sorted tables.
//!
//! An icon theme of an extension ([`IconPack`]) goes first where it has an icon.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use gpui::{
    AnyElement, Image, ImageFormat, IntoElement, Rgba, SharedString, Styled, img, rgba, svg,
};

use crate::Icon;
use crate::theme::{self, Appearance, scaled};

/// The color family of a file icon; the theme's appearance picks the shade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Blue,
    Yellow,
    Orange,
    Red,
    Green,
    Purple,
    Pink,
    Teal,
    Gray,
}

impl Hue {
    pub fn color(self, appearance: Appearance) -> Rgba {
        let (dark, light) = match self {
            Hue::Blue => (0x5b9fd6ff, 0x2468b2ff),
            Hue::Yellow => (0xd9bd55ff, 0x8a6a00ff),
            Hue::Orange => (0xe08a4fff, 0xb4540fff),
            Hue::Red => (0xdd6570ff, 0xc0313fff),
            Hue::Green => (0x85b965ff, 0x43781fff),
            Hue::Purple => (0xa685d9ff, 0x7446b8ff),
            Hue::Pink => (0xd97aa8ff, 0xb03f7bff),
            Hue::Teal => (0x4fb3b0ff, 0x0f7a77ff),
            Hue::Gray => (0x8a929cff, 0x656d76ff),
        };
        rgba(match appearance {
            Appearance::Dark => dark,
            Appearance::Light => light,
        })
    }
}

/// How a file is shown in lists and tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIcon {
    pub icon: Icon,
    pub hue: Hue,
}

const fn of(icon: Icon, hue: Hue) -> FileIcon {
    FileIcon { icon, hue }
}

const UNKNOWN: FileIcon = of(Icon::File, Hue::Gray);
const CODE: Icon = Icon::FileCode;

/// The longest name or extension in the tables; anything longer matches nothing.
const MAX_KEY: usize = 24;

/// Whole file names, lowercase and sorted.
const NAMES: &[(&str, FileIcon)] = &[
    (".clang-format", of(Icon::FileConfig, Hue::Gray)),
    (".clangd", of(Icon::FileConfig, Hue::Gray)),
    (".dockerignore", of(Icon::FileContainer, Hue::Gray)),
    (".editorconfig", of(Icon::FileConfig, Hue::Gray)),
    (".env", of(Icon::FileConfig, Hue::Yellow)),
    (".gitattributes", of(Icon::SourceControl, Hue::Orange)),
    (".gitconfig", of(Icon::SourceControl, Hue::Orange)),
    (".gitignore", of(Icon::SourceControl, Hue::Orange)),
    (".gitmodules", of(Icon::SourceControl, Hue::Orange)),
    (".npmrc", of(Icon::FilePackage, Hue::Red)),
    (".prettierignore", of(Icon::FileConfig, Hue::Gray)),
    (".prettierrc", of(Icon::FileConfig, Hue::Pink)),
    ("agents.md", of(Icon::Sparkle, Hue::Purple)),
    ("androidmanifest.xml", of(Icon::FileConfig, Hue::Green)),
    ("build.gradle", of(Icon::FileConfig, Hue::Teal)),
    ("build.gradle.kts", of(Icon::FileConfig, Hue::Teal)),
    ("build.sbt", of(Icon::FilePackage, Hue::Red)),
    ("build.zig", of(Icon::FilePackage, Hue::Yellow)),
    ("cargo.lock", of(Icon::FileLock, Hue::Gray)),
    ("cargo.toml", of(Icon::FilePackage, Hue::Orange)),
    ("claude.md", of(Icon::Sparkle, Hue::Orange)),
    ("cmakelists.txt", of(Icon::FileConfig, Hue::Blue)),
    ("compose.yaml", of(Icon::FileContainer, Hue::Blue)),
    ("compose.yml", of(Icon::FileContainer, Hue::Blue)),
    ("composer.json", of(Icon::FilePackage, Hue::Purple)),
    ("composer.lock", of(Icon::FileLock, Hue::Gray)),
    ("copying", of(Icon::FileText, Hue::Yellow)),
    ("docker-compose.yaml", of(Icon::FileContainer, Hue::Blue)),
    ("docker-compose.yml", of(Icon::FileContainer, Hue::Blue)),
    ("dockerfile", of(Icon::FileContainer, Hue::Blue)),
    ("gemfile", of(Icon::FileRuby, Hue::Red)),
    ("gemini.md", of(Icon::Sparkle, Hue::Blue)),
    ("gnumakefile", of(Icon::FileConfig, Hue::Orange)),
    ("go.mod", of(Icon::FilePackage, Hue::Teal)),
    ("go.sum", of(Icon::FileLock, Hue::Gray)),
    ("gradlew", of(Icon::FileTerminal, Hue::Teal)),
    ("gradlew.bat", of(Icon::FileTerminal, Hue::Teal)),
    ("jenkinsfile", of(Icon::FileConfig, Hue::Red)),
    ("justfile", of(Icon::FileConfig, Hue::Orange)),
    ("licence", of(Icon::FileText, Hue::Yellow)),
    ("license", of(Icon::FileText, Hue::Yellow)),
    ("license.md", of(Icon::FileText, Hue::Yellow)),
    ("license.txt", of(Icon::FileText, Hue::Yellow)),
    ("makefile", of(Icon::FileConfig, Hue::Orange)),
    ("mix.exs", of(Icon::FilePackage, Hue::Purple)),
    ("package-lock.json", of(Icon::FileLock, Hue::Gray)),
    ("package.json", of(Icon::FilePackage, Hue::Red)),
    ("package.swift", of(Icon::FilePackage, Hue::Orange)),
    ("pnpm-lock.yaml", of(Icon::FileLock, Hue::Gray)),
    ("podfile", of(Icon::FileRuby, Hue::Red)),
    ("podfile.lock", of(Icon::FileLock, Hue::Gray)),
    ("poetry.lock", of(Icon::FileLock, Hue::Gray)),
    ("pom.xml", of(Icon::FilePackage, Hue::Red)),
    ("procfile", of(Icon::FileConfig, Hue::Purple)),
    ("pubspec.lock", of(Icon::FileLock, Hue::Gray)),
    ("pubspec.yaml", of(Icon::FilePackage, Hue::Teal)),
    ("pyproject.toml", of(Icon::FilePackage, Hue::Blue)),
    ("rakefile", of(Icon::FileRuby, Hue::Red)),
    ("readme", of(Icon::Info, Hue::Blue)),
    ("readme.md", of(Icon::Info, Hue::Blue)),
    ("readme.txt", of(Icon::Info, Hue::Blue)),
    ("requirements.txt", of(Icon::FilePackage, Hue::Blue)),
    ("settings.gradle", of(Icon::FileConfig, Hue::Teal)),
    ("settings.gradle.kts", of(Icon::FileConfig, Hue::Teal)),
    ("tsconfig.json", of(Icon::FileConfig, Hue::Blue)),
    ("yarn.lock", of(Icon::FileLock, Hue::Gray)),
];

/// Extensions (the part after the last dot), lowercase and sorted.
const EXTENSIONS: &[(&str, FileIcon)] = &[
    ("7z", of(Icon::FileArchive, Hue::Yellow)),
    ("aab", of(Icon::FileArchive, Hue::Red)),
    ("ada", of(CODE, Hue::Blue)),
    ("adb", of(CODE, Hue::Blue)),
    ("ads", of(CODE, Hue::Blue)),
    ("apk", of(Icon::FileArchive, Hue::Red)),
    ("arb", of(Icon::FileBraces, Hue::Yellow)),
    ("asm", of(CODE, Hue::Orange)),
    ("aspx", of(CODE, Hue::Orange)),
    ("astro", of(CODE, Hue::Orange)),
    ("avif", of(Icon::FileImage, Hue::Purple)),
    ("awk", of(CODE, Hue::Green)),
    ("axaml", of(CODE, Hue::Orange)),
    ("bas", of(CODE, Hue::Purple)),
    ("bash", of(Icon::FileTerminal, Hue::Green)),
    ("bat", of(Icon::FileTerminal, Hue::Blue)),
    ("bib", of(Icon::FileText, Hue::Teal)),
    ("bmp", of(Icon::FileImage, Hue::Purple)),
    ("bzl", of(Icon::FilePython, Hue::Blue)),
    ("c", of(Icon::FileC, Hue::Blue)),
    ("c++", of(Icon::FileCpp, Hue::Blue)),
    ("cbl", of(CODE, Hue::Orange)),
    ("cc", of(Icon::FileCpp, Hue::Blue)),
    ("cfg", of(Icon::FileConfig, Hue::Gray)),
    ("cginc", of(CODE, Hue::Purple)),
    ("cjs", of(Icon::FileJavascript, Hue::Yellow)),
    ("cl", of(CODE, Hue::Blue)),
    ("clj", of(CODE, Hue::Green)),
    ("cljc", of(CODE, Hue::Green)),
    ("cljs", of(CODE, Hue::Green)),
    ("cls", of(Icon::FileText, Hue::Teal)),
    ("cmake", of(Icon::FileConfig, Hue::Blue)),
    ("cmd", of(Icon::FileTerminal, Hue::Blue)),
    ("cob", of(CODE, Hue::Orange)),
    ("coffee", of(CODE, Hue::Yellow)),
    ("comp", of(CODE, Hue::Purple)),
    ("conf", of(Icon::FileConfig, Hue::Gray)),
    ("containerfile", of(Icon::FileContainer, Hue::Blue)),
    ("cpp", of(Icon::FileCpp, Hue::Blue)),
    ("cppm", of(CODE, Hue::Orange)),
    ("cpy", of(CODE, Hue::Orange)),
    ("cr", of(CODE, Hue::Red)),
    ("cs", of(Icon::FileCsharp, Hue::Green)),
    ("cshtml", of(CODE, Hue::Purple)),
    ("cson", of(CODE, Hue::Yellow)),
    ("csproj", of(Icon::FileConfig, Hue::Blue)),
    ("css", of(Icon::FileHash, Hue::Blue)),
    ("csv", of(Icon::FileTable, Hue::Green)),
    ("csx", of(Icon::FileCsharp, Hue::Blue)),
    ("cts", of(Icon::FileTypescript, Hue::Blue)),
    ("cu", of(CODE, Hue::Orange)),
    ("cuh", of(CODE, Hue::Orange)),
    ("cxx", of(Icon::FileCpp, Hue::Blue)),
    ("d", of(CODE, Hue::Red)),
    ("dart", of(CODE, Hue::Teal)),
    ("db", of(Icon::FileDatabase, Hue::Pink)),
    ("ddl", of(Icon::FileDatabase, Hue::Pink)),
    ("desktop", of(Icon::FileConfig, Hue::Gray)),
    ("di", of(CODE, Hue::Red)),
    ("diff", of(Icon::SourceControl, Hue::Green)),
    ("dml", of(Icon::FileDatabase, Hue::Pink)),
    ("dockerfile", of(Icon::FileContainer, Hue::Blue)),
    ("dpr", of(CODE, Hue::Orange)),
    ("edn", of(CODE, Hue::Green)),
    ("ejs", of(CODE, Hue::Orange)),
    ("el", of(CODE, Hue::Purple)),
    ("elixir", of(CODE, Hue::Purple)),
    ("elm", of(CODE, Hue::Orange)),
    ("env", of(Icon::FileConfig, Hue::Yellow)),
    ("erb", of(Icon::FileRuby, Hue::Red)),
    ("erl", of(CODE, Hue::Red)),
    ("ex", of(CODE, Hue::Purple)),
    ("exs", of(CODE, Hue::Purple)),
    ("f", of(CODE, Hue::Blue)),
    ("f03", of(CODE, Hue::Blue)),
    ("f08", of(CODE, Hue::Blue)),
    ("f90", of(CODE, Hue::Blue)),
    ("f95", of(CODE, Hue::Blue)),
    ("fish", of(Icon::FileTerminal, Hue::Green)),
    ("fnl", of(CODE, Hue::Blue)),
    ("for", of(CODE, Hue::Blue)),
    ("frag", of(CODE, Hue::Purple)),
    ("fs", of(CODE, Hue::Blue)),
    ("fsi", of(CODE, Hue::Blue)),
    ("fsproj", of(Icon::FileConfig, Hue::Blue)),
    ("fsx", of(CODE, Hue::Blue)),
    ("fx", of(CODE, Hue::Orange)),
    ("gemspec", of(Icon::FileRuby, Hue::Red)),
    ("geojson", of(Icon::FileBraces, Hue::Yellow)),
    ("geom", of(CODE, Hue::Purple)),
    ("gif", of(Icon::FileImage, Hue::Purple)),
    ("gleam", of(CODE, Hue::Green)),
    ("glsl", of(CODE, Hue::Purple)),
    ("go", of(Icon::FileGo, Hue::Teal)),
    ("gql", of(CODE, Hue::Pink)),
    ("gradle", of(Icon::FileConfig, Hue::Teal)),
    ("graphql", of(CODE, Hue::Pink)),
    ("groovy", of(CODE, Hue::Teal)),
    ("gvy", of(CODE, Hue::Teal)),
    ("gz", of(Icon::FileArchive, Hue::Yellow)),
    ("h", of(Icon::FileC, Hue::Purple)),
    ("h++", of(Icon::FileCpp, Hue::Blue)),
    ("handlebars", of(CODE, Hue::Orange)),
    ("hbs", of(CODE, Hue::Orange)),
    ("hcl", of(CODE, Hue::Purple)),
    ("heex", of(CODE, Hue::Purple)),
    ("hh", of(Icon::FileCpp, Hue::Blue)),
    ("hlsl", of(CODE, Hue::Orange)),
    ("hpp", of(Icon::FileCpp, Hue::Purple)),
    ("hrl", of(CODE, Hue::Red)),
    ("hs", of(CODE, Hue::Purple)),
    ("htm", of(CODE, Hue::Orange)),
    ("html", of(CODE, Hue::Orange)),
    ("hxx", of(Icon::FileCpp, Hue::Blue)),
    ("ico", of(Icon::FileImage, Hue::Purple)),
    ("iml", of(Icon::FileConfig, Hue::Gray)),
    ("ini", of(Icon::FileConfig, Hue::Gray)),
    ("inl", of(Icon::FileCpp, Hue::Blue)),
    ("ino", of(CODE, Hue::Teal)),
    ("ipa", of(Icon::FileArchive, Hue::Red)),
    ("ipp", of(Icon::FileCpp, Hue::Blue)),
    ("ipynb", of(Icon::FilePython, Hue::Orange)),
    ("iss", of(Icon::FileConfig, Hue::Blue)),
    ("jade", of(CODE, Hue::Yellow)),
    ("jar", of(Icon::FileArchive, Hue::Red)),
    ("java", of(Icon::FileJava, Hue::Red)),
    ("jinja", of(CODE, Hue::Orange)),
    ("jinja2", of(CODE, Hue::Orange)),
    ("jl", of(CODE, Hue::Purple)),
    ("jpeg", of(Icon::FileImage, Hue::Purple)),
    ("jpg", of(Icon::FileImage, Hue::Purple)),
    ("js", of(Icon::FileJavascript, Hue::Yellow)),
    ("json", of(Icon::FileBraces, Hue::Yellow)),
    ("json5", of(Icon::FileBraces, Hue::Yellow)),
    ("jsonc", of(Icon::FileBraces, Hue::Yellow)),
    ("jsonl", of(Icon::FileBraces, Hue::Yellow)),
    ("jsx", of(Icon::FileReact, Hue::Teal)),
    ("kt", of(CODE, Hue::Purple)),
    ("kts", of(CODE, Hue::Purple)),
    ("less", of(Icon::FileHash, Hue::Purple)),
    ("lisp", of(CODE, Hue::Blue)),
    ("lock", of(Icon::FileLock, Hue::Gray)),
    ("log", of(Icon::FileText, Hue::Gray)),
    ("lpr", of(CODE, Hue::Orange)),
    ("lsp", of(CODE, Hue::Blue)),
    ("lua", of(CODE, Hue::Blue)),
    ("m", of(CODE, Hue::Orange)),
    ("mak", of(Icon::FileConfig, Hue::Orange)),
    ("make", of(Icon::FileConfig, Hue::Orange)),
    ("markdown", of(Icon::FileMarkdown, Hue::Blue)),
    ("md", of(Icon::FileMarkdown, Hue::Blue)),
    ("mdx", of(Icon::FileMarkdown, Hue::Yellow)),
    ("metal", of(CODE, Hue::Purple)),
    ("mjs", of(Icon::FileJavascript, Hue::Yellow)),
    ("mk", of(Icon::FileConfig, Hue::Orange)),
    ("mkv", of(Icon::FileMedia, Hue::Pink)),
    ("ml", of(CODE, Hue::Orange)),
    ("mli", of(CODE, Hue::Orange)),
    ("mlx", of(CODE, Hue::Orange)),
    ("mm", of(CODE, Hue::Orange)),
    ("mov", of(Icon::FileMedia, Hue::Pink)),
    ("mp3", of(Icon::FileMedia, Hue::Pink)),
    ("mp4", of(Icon::FileMedia, Hue::Pink)),
    ("mts", of(Icon::FileTypescript, Hue::Blue)),
    ("mustache", of(CODE, Hue::Orange)),
    ("nasm", of(CODE, Hue::Orange)),
    ("nim", of(CODE, Hue::Yellow)),
    ("nimble", of(CODE, Hue::Yellow)),
    ("nims", of(CODE, Hue::Blue)),
    ("nix", of(CODE, Hue::Blue)),
    ("njk", of(CODE, Hue::Orange)),
    ("nomad", of(CODE, Hue::Purple)),
    ("nu", of(CODE, Hue::Green)),
    ("nuspec", of(Icon::FilePackage, Hue::Blue)),
    ("odin", of(CODE, Hue::Orange)),
    ("otf", of(Icon::FileFont, Hue::Red)),
    ("pas", of(CODE, Hue::Orange)),
    ("patch", of(Icon::SourceControl, Hue::Green)),
    ("pdf", of(Icon::FileText, Hue::Red)),
    ("php", of(Icon::FilePhp, Hue::Purple)),
    ("php8", of(Icon::FilePhp, Hue::Purple)),
    ("phtml", of(Icon::FilePhp, Hue::Purple)),
    ("pl", of(CODE, Hue::Blue)),
    ("plist", of(CODE, Hue::Orange)),
    ("pm", of(CODE, Hue::Teal)),
    ("png", of(Icon::FileImage, Hue::Purple)),
    ("podspec", of(Icon::FileRuby, Hue::Red)),
    ("pp", of(CODE, Hue::Orange)),
    ("prisma", of(CODE, Hue::Teal)),
    ("properties", of(Icon::FileConfig, Hue::Gray)),
    ("props", of(Icon::FileConfig, Hue::Gray)),
    ("proto", of(CODE, Hue::Teal)),
    ("ps1", of(Icon::FileTerminal, Hue::Blue)),
    ("ps1xml", of(Icon::FileTerminal, Hue::Blue)),
    ("psd1", of(Icon::FileTerminal, Hue::Blue)),
    ("psm1", of(Icon::FileTerminal, Hue::Blue)),
    ("pug", of(CODE, Hue::Yellow)),
    ("py", of(Icon::FilePython, Hue::Blue)),
    ("pyi", of(Icon::FilePython, Hue::Yellow)),
    ("pyw", of(Icon::FilePython, Hue::Blue)),
    ("r", of(CODE, Hue::Blue)),
    ("rake", of(Icon::FileRuby, Hue::Red)),
    ("raku", of(CODE, Hue::Teal)),
    ("rar", of(Icon::FileArchive, Hue::Yellow)),
    ("razor", of(CODE, Hue::Purple)),
    ("rb", of(Icon::FileRuby, Hue::Red)),
    ("re", of(CODE, Hue::Orange)),
    ("rei", of(CODE, Hue::Orange)),
    ("res", of(CODE, Hue::Red)),
    ("resi", of(CODE, Hue::Red)),
    ("resx", of(CODE, Hue::Green)),
    ("rkt", of(CODE, Hue::Blue)),
    ("rnc", of(CODE, Hue::Orange)),
    ("rs", of(Icon::FileRust, Hue::Orange)),
    ("rst", of(Icon::FileText, Hue::Teal)),
    ("ru", of(Icon::FileRuby, Hue::Red)),
    ("s", of(CODE, Hue::Orange)),
    ("sass", of(Icon::FileHash, Hue::Pink)),
    ("sbt", of(CODE, Hue::Red)),
    ("sc", of(CODE, Hue::Red)),
    ("scala", of(CODE, Hue::Red)),
    ("scm", of(CODE, Hue::Gray)),
    ("scss", of(Icon::FileHash, Hue::Pink)),
    ("sh", of(Icon::FileTerminal, Hue::Green)),
    ("shader", of(CODE, Hue::Purple)),
    ("sln", of(Icon::FileConfig, Hue::Blue)),
    ("slnx", of(Icon::FileConfig, Hue::Blue)),
    ("sol", of(CODE, Hue::Teal)),
    ("sql", of(Icon::FileDatabase, Hue::Pink)),
    ("sqlite", of(Icon::FileDatabase, Hue::Pink)),
    ("ss", of(CODE, Hue::Blue)),
    ("star", of(Icon::FilePython, Hue::Blue)),
    ("storyboard", of(CODE, Hue::Orange)),
    ("sty", of(Icon::FileText, Hue::Teal)),
    ("styl", of(CODE, Hue::Green)),
    ("sv", of(CODE, Hue::Teal)),
    ("svelte", of(CODE, Hue::Red)),
    ("svg", of(Icon::FileImage, Hue::Orange)),
    ("svh", of(CODE, Hue::Teal)),
    ("swift", of(CODE, Hue::Orange)),
    ("t", of(CODE, Hue::Teal)),
    ("tar", of(Icon::FileArchive, Hue::Yellow)),
    ("targets", of(Icon::FileConfig, Hue::Gray)),
    ("tcl", of(CODE, Hue::Teal)),
    ("tesc", of(CODE, Hue::Purple)),
    ("tese", of(CODE, Hue::Purple)),
    ("tex", of(Icon::FileText, Hue::Teal)),
    ("tf", of(CODE, Hue::Purple)),
    ("tfvars", of(CODE, Hue::Purple)),
    ("tk", of(CODE, Hue::Teal)),
    ("toml", of(Icon::FileConfig, Hue::Gray)),
    ("ts", of(Icon::FileTypescript, Hue::Blue)),
    ("tsv", of(Icon::FileTable, Hue::Green)),
    ("tsx", of(Icon::FileReact, Hue::Blue)),
    ("ttf", of(Icon::FileFont, Hue::Red)),
    ("twig", of(CODE, Hue::Orange)),
    ("txt", of(Icon::FileText, Hue::Gray)),
    ("typ", of(CODE, Hue::Blue)),
    ("v", of(CODE, Hue::Blue)),
    ("vb", of(CODE, Hue::Purple)),
    ("vbproj", of(Icon::FileConfig, Hue::Blue)),
    ("vbs", of(CODE, Hue::Purple)),
    ("vert", of(CODE, Hue::Purple)),
    ("vh", of(CODE, Hue::Teal)),
    ("vhd", of(CODE, Hue::Teal)),
    ("vhdl", of(CODE, Hue::Teal)),
    ("vim", of(CODE, Hue::Green)),
    ("vue", of(Icon::FileVue, Hue::Green)),
    ("vv", of(CODE, Hue::Blue)),
    ("war", of(Icon::FileArchive, Hue::Red)),
    ("wasm", of(CODE, Hue::Purple)),
    ("wav", of(Icon::FileMedia, Hue::Pink)),
    ("webm", of(Icon::FileMedia, Hue::Pink)),
    ("webmanifest", of(Icon::FileBraces, Hue::Yellow)),
    ("webp", of(Icon::FileImage, Hue::Purple)),
    ("wgsl", of(CODE, Hue::Purple)),
    ("woff", of(Icon::FileFont, Hue::Red)),
    ("woff2", of(Icon::FileFont, Hue::Red)),
    ("xaml", of(CODE, Hue::Orange)),
    ("xhtml", of(CODE, Hue::Orange)),
    ("xib", of(CODE, Hue::Orange)),
    ("xml", of(CODE, Hue::Orange)),
    ("xsd", of(CODE, Hue::Orange)),
    ("xsl", of(CODE, Hue::Orange)),
    ("xslt", of(CODE, Hue::Orange)),
    ("yaml", of(Icon::FileConfig, Hue::Purple)),
    ("yml", of(Icon::FileConfig, Hue::Purple)),
    ("zig", of(CODE, Hue::Yellow)),
    ("zip", of(Icon::FileArchive, Hue::Yellow)),
    ("zir", of(CODE, Hue::Purple)),
    ("zon", of(CODE, Hue::Yellow)),
    ("zsh", of(Icon::FileTerminal, Hue::Green)),
];

fn find(table: &[(&str, FileIcon)], key: &str) -> Option<FileIcon> {
    let mut buffer = [0u8; MAX_KEY];
    let lower = buffer.get_mut(..key.len())?;
    lower.copy_from_slice(key.as_bytes());
    lower.make_ascii_lowercase();
    let lower: &[u8] = lower;
    table
        .binary_search_by(|(k, _)| k.as_bytes().cmp(lower))
        .ok()
        .map(|i| table[i].1)
}

/// Which picture (an index) a name gets in an [`IconPack`]. Names are lower case.
#[derive(Debug, Default)]
pub struct IconTable {
    pub file: Option<u32>,
    pub folder: Option<u32>,
    pub folder_open: Option<u32>,
    pub extensions: HashMap<String, u32>,
    pub files: HashMap<String, u32>,
    pub folders: HashMap<String, u32>,
    pub folders_open: HashMap<String, u32>,
}

/// An icon theme of an extension.
pub struct IconPack {
    pub name: SharedString,
    images: Vec<Arc<Image>>,
    dark: IconTable,
    /// What is different on a light theme.
    light: IconTable,
}

/// The longest name looked up in a pack.
const MAX_PACK_KEY: usize = 64;

impl IconPack {
    /// `svgs` are pictures that were checked; they are drawn in the background when first
    /// needed.
    pub fn new(name: SharedString, svgs: Vec<String>, dark: IconTable, light: IconTable) -> Self {
        let image = |svg: String| Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()));
        Self {
            name,
            images: svgs.into_iter().map(image).collect(),
            dark,
            light,
        }
    }

    fn pick(
        &self,
        appearance: Appearance,
        find: impl Fn(&IconTable) -> Option<u32>,
    ) -> Option<u32> {
        let light = match appearance {
            Appearance::Light => find(&self.light),
            Appearance::Dark => None,
        };
        light.or_else(|| find(&self.dark))
    }

    fn file(&self, name: &str, appearance: Appearance) -> Option<u32> {
        let whole = with_lower(name, |name| {
            self.pick(appearance, |t| t.files.get(name).copied())
        });
        whole
            // `a.test.ts`: first "test.ts", then "ts".
            .or_else(|| {
                name.match_indices('.')
                    .rev()
                    .take(4)
                    .fold(None, |best, (dot, _)| {
                        with_lower(&name[dot + 1..], |end| {
                            self.pick(appearance, |t| t.extensions.get(end).copied())
                        })
                        .or(best)
                    })
            })
            .or_else(|| self.pick(appearance, |t| t.file))
    }

    fn folder(&self, name: &str, open: bool, appearance: Appearance) -> Option<u32> {
        with_lower(name, |name| {
            self.pick(appearance, |t| {
                let names = if open { &t.folders_open } else { &t.folders };
                names.get(name).copied()
            })
        })
        .or_else(|| {
            self.pick(appearance, |t| match open {
                true => t.folder_open.or(t.folder),
                false => t.folder,
            })
        })
    }

    fn element(&self, index: u32) -> Option<AnyElement> {
        let image = self.images.get(index as usize)?.clone();
        Some(img(image).size(scaled(16.)).flex_none().into_any_element())
    }
}

/// Calls `find` with `name` in lower case, if it is short enough to be in a table.
fn with_lower(name: &str, find: impl FnOnce(&str) -> Option<u32>) -> Option<u32> {
    let mut buffer = [0u8; MAX_PACK_KEY];
    let lower = buffer.get_mut(..name.len())?;
    lower.copy_from_slice(name.as_bytes());
    lower.make_ascii_lowercase();
    find(std::str::from_utf8(lower).ok()?)
}

static PACK: RwLock<Option<Arc<IconPack>>> = RwLock::new(None);

/// Uses the icons of `pack`, or only our own. Views pick it up on their next render.
pub fn set_icon_pack(pack: Option<Arc<IconPack>>) {
    *PACK.write().unwrap_or_else(|p| p.into_inner()) = pack;
}

/// The icon theme in use, if it is an extension's.
pub fn icon_pack() -> Option<Arc<IconPack>> {
    PACK.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Whether folders have icons, and not only an arrow.
pub fn has_folder_icons() -> bool {
    let pack = PACK.read().unwrap_or_else(|p| p.into_inner());
    pack.as_ref().is_some_and(|pack| pack.dark.folder.is_some())
}

/// The icon of a folder. `None` without an icon theme: our own icons have none.
pub fn folder_icon(name: &str, open: bool) -> Option<AnyElement> {
    let pack = PACK.read().unwrap_or_else(|p| p.into_inner());
    let pack = pack.as_ref()?;
    pack.element(pack.folder(name, open, theme::appearance())?)
}

impl FileIcon {
    /// The icon for a file called `name`, from the icon theme in use or else `self`.
    pub fn themed(self, name: &str) -> AnyElement {
        let pack = PACK.read().unwrap_or_else(|p| p.into_inner());
        pack.as_ref()
            .and_then(|pack| pack.element(pack.file(name, theme::appearance())?))
            .unwrap_or_else(|| self.element().into_any_element())
    }

    /// Our own icon for a file called `name` (without its folder).
    pub fn for_name(name: &str) -> Self {
        find(NAMES, name)
            .or_else(|| find(EXTENSIONS, name.rsplit_once('.')?.1))
            // `.env.local`, `Dockerfile.dev`, `LICENSE-MIT`: known by how they start.
            .or_else(|| {
                let end = name.get(1..)?.find(['.', '-', '_'])? + 1;
                find(NAMES, &name[..end])
            })
            .unwrap_or(UNKNOWN)
    }

    /// The icon as an element, in the active theme's shade.
    fn element(self) -> impl IntoElement {
        svg()
            .path(self.icon.path())
            .size(scaled(16.))
            .flex_none()
            .text_color(self.hue.color(theme::appearance()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_and_fit_the_buffer() {
        for table in [NAMES, EXTENSIONS] {
            for pair in table.windows(2) {
                assert!(pair[0].0 < pair[1].0, "{} before {}", pair[0].0, pair[1].0);
            }
            for (key, _) in table {
                assert!(key.len() <= MAX_KEY && *key == key.to_ascii_lowercase());
            }
        }
    }

    #[test]
    fn names_win_over_extensions() {
        let icon = |name| FileIcon::for_name(name);
        assert_eq!(icon("main.rs").icon, Icon::FileRust);
        assert_eq!(icon("MAIN.RS").icon, Icon::FileRust);
        assert_eq!(icon("app.d.ts").icon, Icon::FileTypescript);
        assert_eq!(icon("package.json").icon, Icon::FilePackage);
        assert_eq!(icon("data.json").icon, Icon::FileBraces);
        assert_eq!(icon("Dockerfile").icon, Icon::FileContainer);
        assert_eq!(icon("Dockerfile.dev").icon, Icon::FileContainer);
        assert_eq!(icon(".env.local").hue, Hue::Yellow);
        assert_eq!(icon("LICENSE-MIT"), icon("license"));
        assert_eq!(icon("CLAUDE.md").icon, Icon::Sparkle);
        assert_eq!(icon("notes.md").icon, Icon::FileMarkdown);
    }

    #[test]
    fn a_pack_is_searched_from_the_most_exact_name() {
        let table = |entries: &[(&str, u32)]| -> HashMap<String, u32> {
            entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
        };
        let dark = IconTable {
            file: Some(0),
            folder: Some(1),
            folder_open: Some(2),
            extensions: table(&[("ts", 3), ("test.ts", 4)]),
            files: table(&[("package.json", 5)]),
            folders: table(&[("src", 6)]),
            folders_open: table(&[("src", 7)]),
        };
        let light = IconTable {
            extensions: table(&[("ts", 8)]),
            ..Default::default()
        };
        let pack = IconPack::new("P".into(), vec!["<svg/>".into()], dark, light);
        let file = |name: &str| pack.file(name, Appearance::Dark);
        assert_eq!(file("a.ts"), Some(3));
        assert_eq!(file("A.TEST.TS"), Some(4));
        assert_eq!(file("x.test.ts.ts"), Some(3));
        assert_eq!(file("Package.json"), Some(5));
        for odd in ["", ".", "a.", "日本語", "é.ü", &"x".repeat(500)] {
            assert_eq!(file(odd), Some(0), "{odd}");
        }
        assert_eq!(pack.file("a.ts", Appearance::Light), Some(8));
        assert_eq!(pack.file("a.test.ts", Appearance::Light), Some(4));
        assert_eq!(pack.folder("SRC", false, Appearance::Dark), Some(6));
        assert_eq!(pack.folder("src", true, Appearance::Light), Some(7));
        assert_eq!(pack.folder("other", true, Appearance::Dark), Some(2));
        // A number that is not in the pack draws nothing, rather than failing.
        assert!(pack.element(0).is_some() && pack.element(9).is_none());
    }

    #[test]
    fn odd_names_get_the_plain_icon() {
        let long = "x".repeat(400);
        for name in ["", ".", "..", "a.", "noext", "é.ü", "日本語", long.as_str()] {
            assert_eq!(FileIcon::for_name(name), UNKNOWN, "{name}");
        }
        assert_eq!(
            FileIcon::for_name(&format!("{long}.rs")).icon,
            Icon::FileRust
        );
    }
}
