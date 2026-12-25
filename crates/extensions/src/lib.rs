//! VS Code extensions, as far as they can work without VS Code (ADR-026, ADR-027).
//!
//! An extension's themes, file icons and snippets are data: installing one converts them
//! into our own format and keeps only that: a file per extension, and one per icon theme.
//! The language server inside it is kept too, for the few in [`server_recipe`]. Its program
//! is kept and run only if the user turned that on ([`programs`]). What was left out is
//! recorded, so the editor can say so.

mod built_in;
mod icons;
pub mod js_debug;
pub mod open_vsx;
mod package;
mod picture;
pub mod programs;
mod servers;
mod snippet;
mod theme;

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use built_in::{CLAUDE_CODE, built_in};
pub use icons::{IconNames, IconTheme};
use package::{Package, resolve};
pub use picture::Picture;
pub use programs::{Access, Program};
pub use servers::{NODE_PROBE, NodeLimits, Python, ServerRecipe, server_recipe};
pub use snippet::Snippet;
pub use theme::{Appearance, Theme};

/// Extensions loaded; more than anyone installs.
const MAX_EXTENSIONS: usize = 500;
const MAX_THEMES: usize = 100;
const MAX_ICON_THEMES: usize = 20;
/// Largest converted extension.
const MAX_STORED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ID: usize = 200;
/// Before every file name: no extension can then be named like a Windows device.
const FILE_PREFIX: &str = "vsix-";
const ICONS_PREFIX: &str = "icons-";
const SERVER_PREFIX: &str = "server-";
const PICTURE_PREFIX: &str = "picture-";

/// An installed extension: what could be converted, and what could not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Extension {
    /// `publisher.name`, lower case.
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub themes: Vec<Theme>,
    #[serde(default)]
    pub snippets: Vec<Snippet>,
    /// The names of its icon themes. They are large and one is used at a time, so each
    /// has a file of its own ([`load_icons`]).
    #[serde(default)]
    pub icon_themes: Vec<String>,
    /// The icon themes themselves, between [`convert`] and [`save`].
    #[serde(skip)]
    icons: Vec<IconTheme>,
    /// The picture it shows itself with, between [`convert`] and [`save`]. After that it
    /// has a file of its own, read when it is on the screen ([`load_picture`]).
    #[serde(skip)]
    picture: Option<Picture>,
    /// Whether its language server is kept beside this file ([`server_recipe`]).
    #[serde(default)]
    pub server: bool,
    /// Its program, if that is kept and may run.
    #[serde(default)]
    pub program: Option<Program>,
    /// What does not work, in words for the user.
    #[serde(default)]
    pub left_out: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    name: String,
    publisher: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    license: Value,
    #[serde(default)]
    icon: Value,
    #[serde(default)]
    main: Value,
    #[serde(default)]
    browser: Value,
    #[serde(default)]
    contributes: BTreeMap<String, Value>,
}

/// Text from an extension as one line of at most `max` characters, without characters
/// that hide or reorder what is on the screen.
pub(crate) fn clean(text: &str, max: usize) -> String {
    let hides = |c: char| {
        matches!(
            c,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{61c}' | '\u{feff}'
        )
    };
    let text: String = text
        .chars()
        .filter(|c| !hides(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect();
    text.trim().to_owned()
}

/// `publisher.name` in lower case, if both hold only what VS Code allows in them.
pub fn extension_id(publisher: &str, name: &str) -> Option<String> {
    let valid = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.contains("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let id = format!("{publisher}.{name}").to_ascii_lowercase();
    (valid(publisher) && valid(name) && id.len() <= MAX_ID).then_some(id)
}

/// The id of the extension in the package at `path`.
pub fn id_of(path: &Path) -> Result<String> {
    let manifest: Manifest = Package::open(path)?
        .json("package.json")
        .context("this is not a VS Code extension")?;
    extension_id(&manifest.publisher, &manifest.name).context("the extension has no valid name")
}

/// Converts the package at `path`, with its program if `programs` may run. Fails if
/// nothing in it can work.
pub fn convert(path: &Path, programs: bool) -> Result<Extension> {
    let mut package = Package::open(path)?;
    let whole: Value = package
        .json("package.json")
        .context("this is not a VS Code extension")?;
    let manifest = Manifest::deserialize(&whole).context("this is not a VS Code extension")?;
    let id = extension_id(&manifest.publisher, &manifest.name)
        .context("the extension has no valid name")?;
    // Texts such as "%name%" are looked up in a file of translations (English here).
    let texts: BTreeMap<String, Value> = package.json("package.nls.json").unwrap_or_default();
    let tr = |text: &str, max: usize| {
        let key = text.strip_prefix('%').and_then(|t| t.strip_suffix('%'));
        let found = key.and_then(|key| match texts.get(key)? {
            Value::String(text) => Some(text.as_str()),
            entry => entry.get("message")?.as_str(),
        });
        clean(found.unwrap_or(text), max)
    };

    let mut extension = Extension {
        name: tr(&manifest.display_name, 100),
        publisher: clean(&manifest.publisher, 100),
        version: clean(&manifest.version, 40),
        description: tr(&manifest.description, 300),
        license: clean(manifest.license.as_str().unwrap_or_default(), 60),
        themes: Vec::new(),
        snippets: Vec::new(),
        icon_themes: Vec::new(),
        icons: Vec::new(),
        picture: None,
        server: server_recipe(&id).is_some_and(|recipe| package.has(recipe.entry())),
        program: None,
        left_out: Vec::new(),
        id,
    };
    if extension.name.is_empty() {
        extension.name = clean(&manifest.name, 100);
    }
    let entries = |key: &str| -> Vec<Value> {
        match manifest.contributes.get(key) {
            Some(Value::Array(list)) => list.clone(),
            _ => Vec::new(),
        }
    };
    let text = |entry: &Value, key: &str| entry.get(key)?.as_str().map(str::to_owned);
    let mut problems = Vec::new();

    for entry in entries("themes").iter().take(MAX_THEMES) {
        let label = text(entry, "label").or_else(|| text(entry, "id"));
        let name = tr(label.as_deref().unwrap_or(&extension.name), 100);
        let appearance = match entry.get("uiTheme").and_then(Value::as_str) {
            Some("vs" | "hc-light") => Appearance::Light,
            _ => Appearance::Dark,
        };
        let theme = text(entry, "path")
            .and_then(|path| resolve("package.json", &path))
            .context("its file is not in the package")
            .and_then(|path| theme::read(&mut package, &path, name.clone(), appearance));
        match theme {
            Ok((theme, readable)) => {
                if !readable {
                    problems.push(format!("Code colors of \"{name}\" (an old theme format)"));
                }
                extension.themes.push(theme);
            }
            Err(err) => problems.push(format!(
                "Theme \"{name}\": {}",
                clean(&format!("{err:#}"), 200)
            )),
        }
    }

    for entry in entries("snippets").iter().take(500) {
        let left = snippet::MAX_SNIPPETS - extension.snippets.len();
        let language = text(entry, "language");
        let read = text(entry, "path")
            .and_then(|path| resolve("package.json", &path))
            .context("its file is not in the package")
            .and_then(|path| package.json::<BTreeMap<String, Value>>(&path));
        match read {
            Ok(file) => extension.snippets.extend(
                snippet::read(&file, language.as_deref())
                    .into_iter()
                    .take(left),
            ),
            Err(err) => problems.push(format!(
                "Snippets for {}: {}",
                clean(language.as_deref().unwrap_or("all languages"), 50),
                clean(&format!("{err:#}"), 200)
            )),
        }
    }

    for entry in entries("iconThemes").iter().take(MAX_ICON_THEMES) {
        let label = text(entry, "label").or_else(|| text(entry, "id"));
        let name = tr(label.as_deref().unwrap_or(&extension.name), 100);
        let icons = text(entry, "path")
            .and_then(|path| resolve("package.json", &path))
            .context("its file is not in the package")
            .and_then(|path| icons::read(&mut package, &path, name.clone()));
        match icons {
            Ok((theme, refused)) => {
                if refused > 0 {
                    problems.push(format!(
                        "Pictures of \"{name}\" with more than plain shapes ({refused})"
                    ));
                }
                extension.icon_themes.push(name);
                extension.icons.push(theme);
            }
            Err(err) => problems.push(format!(
                "Icons \"{name}\": {}",
                clean(&format!("{err:#}"), 200)
            )),
        }
    }

    let has = |key: &str| {
        manifest.contributes.get(key).is_some_and(|v| match v {
            Value::Array(list) => !list.is_empty(),
            Value::Object(map) => !map.is_empty(),
            _ => false,
        })
    };
    // One that can't be shown is no reason to refuse the rest: a drawn one stands in.
    extension.picture = (manifest.icon.as_str())
        .and_then(|path| resolve("package.json", path))
        .and_then(|path| package.bytes(&path, picture::MAX_BYTES).ok()?)
        .and_then(|bytes| Picture::decode(&bytes).ok());

    let runs_code = !manifest.main.is_null() || !manifest.browser.is_null();
    // With its server, or our own way to do the same, the program is not needed.
    if programs && !extension.server && built_in(&extension.id).is_none() {
        extension.program = programs::read(&whole, &package, tr, &mut problems);
    }
    let runs = extension.program.is_some();
    if runs_code && !runs {
        let why = if extension.server {
            "Everything its program does besides the language server"
        } else if built_in(&extension.id).is_some() || programs {
            "Everything its program does (Knurl does not run it)"
        } else {
            "Its program: to have it, turn on \"Run Programs of Extensions\" and install it again"
        };
        problems.push(why.into());
    }
    for (key, words) in [
        ("productIconThemes", "Interface icons"),
        ("grammars", "Highlighting rules (Knurl has its own)"),
        ("keybindings", "Keyboard shortcuts"),
        ("debuggers", programs::OLD_DEBUGGERS),
    ] {
        // With its program, its keys and debuggers are read with it.
        if has(key) && !(runs && (key == "keybindings" || key == "debuggers")) {
            problems.push(words.into());
        }
    }
    problems.truncate(50);
    extension.left_out = problems;

    if extension.themes.is_empty()
        && extension.snippets.is_empty()
        && extension.icons.is_empty()
        && !extension.server
        && !runs
    {
        let name = &extension.name;
        if let Some(instead) = built_in(&extension.id) {
            bail!("{name} is not needed: {instead}");
        }
        if runs_code && !programs {
            bail!(
                "{name} is a program written for VS Code. Themes, file icons, snippets and a few \
                 language servers of extensions work as they are; for programs, turn on \
                 \"Run Programs of Extensions\" in the menu of the Extensions view first"
            );
        }
        if runs_code {
            bail!("{name} is a program for VS Code in a browser, which can't run here");
        }
        match extension.left_out.first() {
            Some(first) => bail!("nothing in {name} works in Knurl: {first}"),
            None => bail!("{name} has no themes, icons or snippets"),
        }
    }
    Ok(extension)
}

/// The folder converted extensions are kept in.
pub fn folder() -> Option<PathBuf> {
    Some(settings::config_dir()?.join("extensions"))
}

fn file_of(folder: &Path, id: &str) -> Option<PathBuf> {
    // The id comes from a file: check it again before it becomes a path.
    let (publisher, name) = id.split_once('.')?;
    (extension_id(publisher, name)? == id).then(|| folder.join(format!("{FILE_PREFIX}{id}.json")))
}

fn icons_file_of(folder: &Path, id: &str, index: usize) -> Option<PathBuf> {
    file_of(folder, id)?;
    Some(folder.join(format!("{ICONS_PREFIX}{id}-{index}.json")))
}

fn picture_file_of(folder: &Path, id: &str) -> Option<PathBuf> {
    file_of(folder, id)?;
    Some(folder.join(format!("{PICTURE_PREFIX}{id}.png")))
}

/// The picture of an installed extension, if one was kept. Disk I/O.
pub fn load_picture(folder: &Path, id: &str) -> Result<Option<Picture>> {
    let path = picture_file_of(folder, id).context("there is no such extension")?;
    let file = match std::fs::File::open(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut bytes = Vec::new();
    // One byte more than allowed is enough to be refused.
    file.take(picture::MAX_BYTES + 1).read_to_end(&mut bytes)?;
    Picture::decode(&bytes).map(Some)
}

/// Keeps `extension` in `folder`, in place of another version of it.
pub fn save(folder: &Path, extension: &Extension) -> Result<()> {
    let path = file_of(folder, &extension.id).context("the extension has no valid name")?;
    let write = |path: &Path, text: String| {
        if text.len() as u64 > MAX_STORED_BYTES {
            bail!("the extension is too large");
        }
        settings::write_config_file(path, &text)
    };
    std::fs::create_dir_all(folder)?;
    // The file that names the others comes last.
    for (index, icons) in extension.icons.iter().enumerate() {
        let path = icons_file_of(folder, &extension.id, index).context("no valid name")?;
        write(&path, serde_json::to_string(icons)?)?;
    }
    let picture = picture_file_of(folder, &extension.id).context("no valid name")?;
    match &extension.picture {
        Some(shown) => text::write_atomically(&picture, &shown.to_png()?)?,
        None => remove_file(&picture)?,
    }
    write(&path, serde_json::to_string(extension)?)?;
    remove_icons(folder, &extension.id, extension.icons.len())
}

/// Where the language server of extension `id` is kept.
pub fn server_folder(folder: &Path, id: &str) -> Option<PathBuf> {
    file_of(folder, id)?;
    Some(folder.join(format!("{SERVER_PREFIX}{id}")))
}

fn remove_server(folder: &Path, id: &str) -> Result<()> {
    let path = server_folder(folder, id).context("there is no such extension")?;
    match std::fs::remove_dir_all(&path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Converts the package at `path` and keeps what can work in `folder`, in place of another
/// version of it. `programs`: whether the user lets extensions run.
pub fn install(folder: &Path, path: &Path, programs: bool) -> Result<Extension> {
    let extension = convert(path, programs)?;
    match extension.program {
        Some(_) => programs::keep(folder, &extension.id, path)?,
        None => programs::remove(folder, &extension.id, false)?,
    }
    let recipe = server_recipe(&extension.id).filter(|_| extension.server);
    let Some(recipe) = recipe else {
        remove_server(folder, &extension.id)?;
        save(folder, &extension)?;
        return Ok(extension);
    };
    // Whole or not at all: unpacked beside its place, then moved there.
    let scratch = Scratch::new(folder)?;
    let unpacked = scratch.path().join("server");
    std::fs::create_dir(&unpacked)?;
    Package::open(path)?
        .unpack(&unpacked, |path| recipe.keeps(path))
        .context("its language server can't be used")?;
    remove_server(folder, &extension.id)?;
    let to = server_folder(folder, &extension.id).context("no valid name")?;
    std::fs::rename(&unpacked, &to).with_context(|| format!("could not write {}", to.display()))?;
    save(folder, &extension)?;
    Ok(extension)
}

/// Removes the icon themes of an extension from number `from` on.
fn remove_icons(folder: &Path, id: &str, from: usize) -> Result<()> {
    (from..MAX_ICON_THEMES)
        .filter_map(|index| icons_file_of(folder, id, index))
        .try_for_each(|path| remove_file(&path))
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Reads icon theme number `index` of an installed extension.
pub fn load_icons(folder: &Path, id: &str, index: usize) -> Result<IconTheme> {
    let path = icons_file_of(folder, id, index).context("there is no such extension")?;
    if std::fs::metadata(&path)?.len() > MAX_STORED_BYTES {
        bail!("it is too large");
    }
    IconTheme::from_json(&std::fs::read_to_string(&path)?)
}

/// A folder for a download, removed with what is in it when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(folder: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        std::fs::create_dir_all(folder)?;
        let path = folder.join(format!("download-{}-{n}", std::process::id()));
        // Ours alone: one left by a crashed program with the same id is not reused.
        if path.exists() {
            std::fs::remove_dir_all(&path)?;
        }
        std::fs::create_dir(&path)
            .with_context(|| format!("could not create {}", path.display()))?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Removes an extension from `folder`.
pub fn remove(folder: &Path, id: &str) -> Result<()> {
    let path = file_of(folder, id).context("there is no such extension")?;
    remove_file(&path)?;
    remove_icons(folder, id, 0)?;
    remove_file(&picture_file_of(folder, id).context("there is no such extension")?)?;
    remove_server(folder, id)?;
    programs::remove(folder, id, true)
}

/// The extensions in `folder` by name, and what is wrong with the ones left out.
pub fn load(folder: &Path) -> (Vec<Extension>, Vec<String>) {
    let mut list = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return (list, problems);
    };
    let files = entries.flatten().filter(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with(FILE_PREFIX) && name.ends_with(".json")
    });
    for entry in files.take(MAX_EXTENSIONS) {
        match load_one(folder, &entry) {
            Ok(extension) => list.push(extension),
            Err(err) => problems.push(format!(
                "The extension in {} can't be used: {err:#}.",
                entry.path().display()
            )),
        }
    }
    list.sort_by_cached_key(|e| (e.name.to_lowercase(), e.id.clone()));
    (list, problems)
}

fn load_one(folder: &Path, entry: &std::fs::DirEntry) -> Result<Extension> {
    if entry.metadata()?.len() > MAX_STORED_BYTES {
        bail!("it is too large");
    }
    let mut extension: Extension = serde_json::from_str(&std::fs::read_to_string(entry.path())?)?;
    if file_of(folder, &extension.id).as_deref() != Some(&entry.path()) {
        bail!("its name does not match its content");
    }
    extension.server &= server_recipe(&extension.id)
        .zip(server_folder(folder, &extension.id))
        .is_some_and(|(recipe, folder)| recipe.is_in(&folder));
    if extension.program.is_some() && !programs::is_kept(folder, &extension.id) {
        extension.program = None;
        extension
            .left_out
            .insert(0, "Its program: the files are gone".into());
    }
    programs::add_page_views(folder, &mut extension);
    Ok(extension)
}

/// The folder of the user's own snippets: `python.json` for one language,
/// `any-name.code-snippets` for the languages each snippet names (as in VS Code).
pub fn user_snippets_folder() -> Option<PathBuf> {
    Some(settings::config_dir()?.join("snippets"))
}

const USER_SNIPPETS: &str = "code-snippets";
const MAX_USER_FILES: usize = 200;
const MAX_USER_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The user's snippets, and what is wrong with the files left out.
pub fn load_user_snippets(folder: &Path) -> (Vec<Snippet>, Vec<String>) {
    let mut snippets = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return (snippets, problems);
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths.into_iter().take(MAX_USER_FILES) {
        let kind = path.extension().and_then(|e| e.to_str());
        let language = match kind {
            Some("json") => path.file_stem().and_then(|s| s.to_str()),
            Some(USER_SNIPPETS) => None,
            _ => continue,
        };
        let read = || -> Result<BTreeMap<String, Value>> {
            if std::fs::metadata(&path)?.len() > MAX_USER_FILE_BYTES {
                bail!("the file is too large");
            }
            let text = std::fs::read_to_string(&path)?;
            if settings::jsonc::is_blank(&text) {
                return Ok(BTreeMap::new());
            }
            Ok(settings::jsonc::parse(&text)?)
        };
        match read() {
            Ok(file) => snippets.extend(snippet::read(&file, language)),
            Err(err) => problems.push(format!(
                "The snippets in {} can't be used: {err:#}.",
                path.display()
            )),
        }
    }
    (snippets, problems)
}

/// The user's snippet file for a language (VS Code's id), or the one for all languages.
/// Made, with an explanation in it, if it does not exist.
pub fn ensure_user_snippets(folder: &Path, language: Option<&str>) -> Result<PathBuf> {
    let path = match language {
        Some(language) => {
            let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
            if language.is_empty() || !language.bytes().all(plain) {
                bail!("not a language: {language}");
            }
            folder.join(format!("{language}.json"))
        }
        None => folder.join(format!("global.{USER_SNIPPETS}")),
    };
    if !path.exists() {
        settings::write_config_file(&path, USER_TEMPLATE)?;
    }
    Ok(path)
}

const USER_TEMPLATE: &str = r#"{
    // Your own snippets, in VS Code's format. Type a prefix and pick the snippet.
    // $1, $2 are the places Tab goes to, ${1:name} has a default, $0 comes last.
    // Places with the same number are filled in together.
    //
    // "Print": {
    //     "prefix": "log",
    //     "body": ["print(\"$1\")", "$0"],
    //     "description": "Print a line"
    // }
}
"#;

#[cfg(test)]
mod tests;
