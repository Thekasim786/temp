//! File icon themes: which picture a file or folder gets from its name.
//!
//! The pictures are SVGs from a stranger, and SVG can hold scripts, links and nested
//! copies that grow without end. Each is checked against a list of plain shapes, and
//! left out if it holds anything else.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::package::{Package, resolve};

const MAX_ICONS: usize = 5000;
/// Names in one table (Material's folders have 4700).
const MAX_NAMES: usize = 20_000;
/// Longest file name or extension looked up.
const MAX_KEY: usize = 64;
const MAX_SVG_BYTES: usize = 64 * 1024;
const MAX_NODES: u32 = 2000;
/// Copies in one picture. Copies of copies multiply, so few are allowed.
const MAX_COPIES: usize = 10;
const MAX_DEPTH: usize = 32;
const SVG: &str = "http://www.w3.org/2000/svg";
/// The size a picture says it has. It is drawn at twice that, and scaled from there.
const SIZE: &str = "16";

/// Which icon (an index into [`IconTheme::icons`]) a name gets. Names are lower case.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IconNames {
    pub file: Option<u32>,
    pub folder: Option<u32>,
    pub folder_open: Option<u32>,
    #[serde(default)]
    pub extensions: HashMap<String, u32>,
    #[serde(default)]
    pub files: HashMap<String, u32>,
    #[serde(default)]
    pub folders: HashMap<String, u32>,
    #[serde(default)]
    pub folders_open: HashMap<String, u32>,
    /// By VS Code's language id.
    #[serde(default)]
    pub languages: HashMap<String, u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IconTheme {
    pub name: String,
    /// Checked SVG files.
    pub icons: Vec<String>,
    pub names: IconNames,
    /// What is different on a light theme.
    pub light: IconNames,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    #[serde(default)]
    icon_definitions: BTreeMap<String, Value>,
    #[serde(flatten)]
    names: SourceNames,
    #[serde(default)]
    light: SourceNames,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SourceNames {
    file: Option<String>,
    folder: Option<String>,
    folder_expanded: Option<String>,
    file_extensions: BTreeMap<String, String>,
    file_names: BTreeMap<String, String>,
    folder_names: BTreeMap<String, String>,
    folder_names_expanded: BTreeMap<String, String>,
    language_ids: BTreeMap<String, String>,
}

/// The pictures of a theme, read when a name first needs them.
struct Icons<'a> {
    package: &'a mut Package,
    path: &'a str,
    definitions: BTreeMap<String, Value>,
    /// By the definition's key; `None` for one that can't be used.
    known: HashMap<String, Option<u32>>,
    /// By the picture's path: many definitions share one.
    files: HashMap<String, Option<u32>>,
    icons: Vec<String>,
    refused: usize,
}

impl Icons<'_> {
    fn get(&mut self, key: &str) -> Result<Option<u32>> {
        if let Some(known) = self.known.get(key) {
            return Ok(*known);
        }
        let file = self
            .definitions
            .get(key)
            .and_then(|d| resolve(self.path, d.get("iconPath")?.as_str()?));
        let index = match file {
            Some(file) => self.file(file)?,
            None => None,
        };
        self.known.insert(key.to_owned(), index);
        Ok(index)
    }

    fn file(&mut self, file: String) -> Result<Option<u32>> {
        if let Some(known) = self.files.get(&file) {
            return Ok(*known);
        }
        if self.icons.len() == MAX_ICONS {
            bail!("it has too many icons");
        }
        // One bad picture is left out; a package that can't be read is an error.
        let index = match self.package.text(&file)?.and_then(|text| check(&text)) {
            Some(svg) => {
                self.icons.push(svg);
                Some(self.icons.len() as u32 - 1)
            }
            None => {
                self.refused += 1;
                None
            }
        };
        self.files.insert(file, index);
        Ok(index)
    }

    fn table(&mut self, source: BTreeMap<String, String>) -> Result<HashMap<String, u32>> {
        let mut table = HashMap::new();
        for (name, key) in source.into_iter().take(MAX_NAMES) {
            // Paths such as `.github/workflows` are not supported.
            if name.is_empty() || name.len() > MAX_KEY || name.contains(['/', '\\']) {
                continue;
            }
            if let Some(index) = self.get(&key)? {
                table.insert(name.to_lowercase(), index);
            }
        }
        Ok(table)
    }

    fn names(&mut self, source: SourceNames) -> Result<IconNames> {
        let mut one = |key: Option<String>| match key {
            Some(key) => self.get(&key),
            None => Ok(None),
        };
        Ok(IconNames {
            file: one(source.file)?,
            folder: one(source.folder)?,
            folder_open: one(source.folder_expanded)?,
            extensions: self.table(source.file_extensions)?,
            files: self.table(source.file_names)?,
            folders: self.table(source.folder_names)?,
            folders_open: self.table(source.folder_names_expanded)?,
            languages: self.table(source.language_ids)?,
        })
    }
}

/// Reads the icon theme in the file at `path`. Also gives how many pictures were left out.
pub(crate) fn read(package: &mut Package, path: &str, name: String) -> Result<(IconTheme, usize)> {
    let source: Source = package.json(path)?;
    let mut icons = Icons {
        package,
        path,
        definitions: source.icon_definitions,
        known: HashMap::new(),
        files: HashMap::new(),
        icons: Vec::new(),
        refused: 0,
    };
    let names = icons.names(source.names)?;
    let light = icons.names(source.light)?;
    if icons.icons.is_empty() {
        bail!("it has no pictures Knurl can draw");
    }
    let refused = icons.refused;
    let icons = icons.icons;
    Ok((
        IconTheme {
            name,
            icons,
            names,
            light,
        },
        refused,
    ))
}

impl IconTheme {
    /// Reads a stored theme. Its pictures are checked again: the file can have been
    /// changed since.
    pub(crate) fn from_json(text: &str) -> Result<Self> {
        let theme: Self = serde_json::from_str(text)?;
        if theme.icons.len() > MAX_ICONS {
            bail!("it has too many icons");
        }
        for icon in &theme.icons {
            check(icon).context("one of its pictures is not allowed")?;
        }
        Ok(theme)
    }
}

/// `text` with a fixed size, if it is an SVG of plain shapes.
fn check(text: &str) -> Option<String> {
    if text.len() > MAX_SVG_BYTES {
        return None;
    }
    let options = roxmltree::ParsingOptions {
        // Also refuses every entity a document defines itself.
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(text, options).ok()?;
    let root = document.root_element();
    if !root.has_tag_name((SVG, "svg")) {
        return None;
    }
    let mut copies = 0;
    let mut pending = vec![(root, 0)];
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            return None;
        }
        if node.tag_name().namespace() == Some(SVG) {
            match node.tag_name().name() {
                "svg" if depth == 0 => {}
                "g" | "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
                | "defs" | "linearGradient" | "radialGradient" | "stop" | "clipPath" | "mask"
                | "symbol" | "style" | "title" | "desc" | "metadata" => {}
                "use" => copies += 1,
                _ => return None,
            }
        }
        for attribute in node.attributes() {
            let link = attribute.name() == "href" && !attribute.value().starts_with('#');
            if link || copies > MAX_COPIES {
                return None;
            }
        }
        pending.extend(
            node.children()
                .filter(roxmltree::Node::is_element)
                .map(|child| (child, depth + 1)),
        );
    }
    // The size: replaced, or added after the tag's name.
    let number = |name: &str| -> Option<f32> {
        let text = root.attribute(name)?.trim();
        let value: f32 = text.strip_suffix("px").unwrap_or(text).parse().ok()?;
        (value.is_finite() && value > 0.).then_some(value)
    };
    let mut start = format!(" width=\"{SIZE}\" height=\"{SIZE}\"");
    if root.attribute("viewBox").is_none() {
        let (width, height) = (number("width")?, number("height")?);
        start.push_str(&format!(" viewBox=\"0 0 {width} {height}\""));
    }
    let mut cuts: Vec<_> = root
        .attributes()
        .filter(|a| a.namespace().is_none() && matches!(a.name(), "width" | "height"))
        .map(|a| a.range())
        .collect();
    cuts.sort_by_key(|range| range.start);
    let at = root.range().start;
    let name = text
        .get(at..)?
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
    let mut out = String::with_capacity(text.len() + start.len());
    // What comes before the root (an XML declaration, comments) is not needed.
    out.push_str(&text[at..at + name]);
    out.push_str(&start);
    let mut from = at + name;
    for cut in cuts {
        out.push_str(&text[from..cut.start]);
        from = cut.end;
    }
    out.push_str(&text[from..root.range().end]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(attributes: &str, inside: &str) -> String {
        format!("<?xml version=\"1.0\"?>\n<svg xmlns=\"{SVG}\" {attributes}>{inside}</svg>")
    }

    #[test]
    fn plain_shapes_are_kept_at_one_size() {
        let checked = check(&svg(
            "width='32' viewBox=\"0 0 32 32\" height=\"32\"",
            "<g><path d=\"M0 0h9\"/></g>",
        ))
        .unwrap();
        let document = roxmltree::Document::parse(&checked).unwrap();
        let root = document.root_element();
        assert_eq!(root.attribute("width"), Some(SIZE));
        assert_eq!(root.attribute("height"), Some(SIZE));
        assert_eq!(root.attribute("viewBox"), Some("0 0 32 32"));
        assert!(checked.contains("M0 0h9") && checked.starts_with("<svg"));
        // Checking a stored one again changes nothing that matters.
        assert!(check(&checked).is_some());

        let checked = check(&svg("width=\"24px\" height=\"12\"", "<path/>")).unwrap();
        assert!(checked.contains("viewBox=\"0 0 24 12\""), "{checked}");
        // Without any size there is nothing to scale from.
        assert!(check(&svg("", "<path/>")).is_none());
    }

    #[test]
    fn anything_but_shapes_is_refused() {
        let view = "viewBox=\"0 0 1 1\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"";
        for inside in [
            "<script>alert(1)</script>",
            "<image href=\"C:/secret.png\"/>",
            "<image xlink:href=\"file:///etc/passwd\"/>",
            "<use xlink:href=\"other.svg#a\"/>",
            "<use href=\"https://example.com/a.svg\"/>",
            "<foreignObject/>",
            "<text>a</text>",
            "<filter/>",
            "<svg/>",
        ] {
            assert!(check(&svg(view, inside)).is_none(), "{inside}");
        }
        assert!(check(&svg(view, "<use xlink:href=\"#a\"/>")).is_some());
        assert!(check(&svg(view, &"<use href=\"#a\"/>".repeat(MAX_COPIES + 1))).is_none());
        assert!(check(&svg(view, &"<g/>".repeat(MAX_NODES as usize))).is_none());
        let deep = "<g>".repeat(MAX_DEPTH + 1) + &"</g>".repeat(MAX_DEPTH + 1);
        assert!(check(&svg(view, &deep)).is_none());
        let bomb = format!(
            "<!DOCTYPE svg [<!ENTITY a \"aaaa\">]>{}",
            svg(view, "<title>&a;</title>")
        );
        assert!(check(&bomb).is_none());
        for text in ["", "<svg/>", "<svg xmlns=", "not xml"] {
            assert!(check(text).is_none(), "{text}");
        }
    }
}
