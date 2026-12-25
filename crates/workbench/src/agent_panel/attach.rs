//! Files and selections attached to the next message, and how they are sent.
//!
//! - A **file** is sent as a reference: ACP agents get a `resource_link` (which every
//!   ACP agent accepts), Claude Code a line naming it. The agent reads it itself,
//!   under its usual rules, so nothing is read here and nothing large is copied.
//!   Only files inside the open folder can be attached.
//! - A **selection** is sent as the text the editor shows, unsaved changes included,
//!   with its file and lines: embedded for ACP agents that accept embedded context,
//!   as text otherwise ([`claude_code::notes`], so a saved Claude Code conversation
//!   shows it as an attachment again). At most [`MAX_SELECTION`] bytes.
//! - An **image** pasted from the clipboard is sent whole, to Claude Code only. Formats
//!   its API does not take (Windows screenshots are bitmaps) are turned into PNG.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use acp::types::{ContentBlock, EmbeddedResource};
use gpui::SharedString;

/// Attachments to one message.
pub(crate) const MAX_ATTACHMENTS: usize = 16;
/// Bytes of one attached selection.
pub(crate) const MAX_SELECTION: usize = 128 * 1024;

/// Bytes of one image: 5 MB once written as base64, the most the API takes.
const MAX_IMAGE: usize = 5 * 1024 * 1024 / 4 * 3;
/// Pixels to a side of an image that is converted (a 16K screen).
const MAX_IMAGE_SIDE: u32 = 16_384;

/// What the conversation shows of an attachment once its message is sent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Attached {
    pub label: SharedString,
    pub selection: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Attachment {
    File {
        /// Absolute, inside the folder.
        path: PathBuf,
        /// The path relative to the folder, with `/`.
        name: SharedString,
    },
    Selection {
        /// The file, if the text has one.
        path: Option<PathBuf>,
        /// The path relative to the folder (or as it is, outside it), or the tab's
        /// title for text without a file.
        name: SharedString,
        /// 1-based lines.
        lines: RangeInclusive<usize>,
        /// The language's name in lowercase, for the code fence ("" for plain text).
        language: SharedString,
        text: String,
    },
    Image {
        /// "Image 1920×1080", say.
        name: SharedString,
        media_type: &'static str,
        data: Arc<[u8]>,
    },
}

impl Attachment {
    /// A file inside `root`.
    pub(crate) fn file(path: PathBuf, root: &Path) -> Self {
        let name = relative_name(&path, root).into();
        Attachment::File { path, name }
    }

    /// Selected text from `path` (or from a tab called `title` without a file).
    /// `None` if the text is empty or larger than [`MAX_SELECTION`].
    pub(crate) fn selection(
        path: Option<PathBuf>,
        title: &str,
        root: Option<&Path>,
        lines: RangeInclusive<usize>,
        language: &str,
        text: String,
    ) -> Option<Self> {
        if text.is_empty() || text.len() > MAX_SELECTION {
            return None;
        }
        let name = match (&path, root) {
            (Some(path), Some(root)) => relative_name(path, root),
            (Some(path), None) => path.display().to_string(),
            (None, _) => title.to_owned(),
        };
        let language = match language {
            "Plain Text" => String::new(),
            other => other.to_lowercase().replace(' ', ""),
        };
        Some(Attachment::Selection {
            path,
            name: name.into(),
            lines,
            language: language.into(),
            text,
        })
    }

    /// As shown on its chip and in the conversation.
    pub(crate) fn label(&self) -> SharedString {
        match self {
            Attachment::File { name, .. } | Attachment::Image { name, .. } => name.clone(),
            Attachment::Selection { name, lines, .. } if lines.start() == lines.end() => {
                format!("{name}:{}", lines.start()).into()
            }
            Attachment::Selection { name, lines, .. } => {
                format!("{name}:{}-{}", lines.start(), lines.end()).into()
            }
        }
    }

    pub(crate) fn attached(&self) -> Attached {
        Attached {
            label: self.label(),
            selection: matches!(self, Attachment::Selection { .. }),
        }
    }

    pub(crate) fn is_image(&self) -> bool {
        matches!(self, Attachment::Image { .. })
    }

    /// Bytes of text this adds to the message, for the message size limit (images have
    /// their own).
    pub(crate) fn size(&self) -> usize {
        match self {
            Attachment::File { name, .. } | Attachment::Image { name, .. } => name.len(),
            Attachment::Selection { text, name, .. } => text.len() + name.len(),
        }
    }

    /// Whether `other` attaches the same thing (attaching it twice does nothing).
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Attachment::File { path: a, .. }, Attachment::File { path: b, .. }) => a == b,
            _ => self == other,
        }
    }

    /// As text, for Claude Code and for ACP agents without embedded context.
    pub(crate) fn as_text(&self) -> String {
        match self {
            Attachment::File { name, .. } => claude_code::notes::file(name),
            // Never sent as text: the panel refuses images for agents without them.
            Attachment::Image { name, .. } => format!("[{name}]"),
            Attachment::Selection { language, text, .. } => {
                claude_code::notes::selection(&self.label(), language, text)
            }
        }
    }

    /// For Claude Code.
    pub(crate) fn part(&self) -> claude_code::Part {
        match self {
            Attachment::Image {
                media_type, data, ..
            } => claude_code::Part::Image {
                media_type,
                data: data.clone(),
            },
            _ => claude_code::Part::Text(self.as_text()),
        }
    }

    /// For ACP agents; `embedded` is whether the agent accepts embedded context.
    pub(crate) fn content_block(&self, embedded: bool) -> ContentBlock {
        match self {
            Attachment::File { path, name } => ContentBlock::ResourceLink {
                name: name.to_string(),
                uri: file_uri(path),
            },
            Attachment::Selection {
                path, lines, text, ..
            } if embedded => ContentBlock::Resource {
                resource: EmbeddedResource {
                    uri: match path {
                        Some(path) => {
                            format!("{}#L{}-L{}", file_uri(path), lines.start(), lines.end())
                        }
                        None => format!("untitled:{}", self.label()),
                    },
                    text: Some(text.clone()),
                },
            },
            Attachment::Selection { .. } | Attachment::Image { .. } => {
                ContentBlock::text(self.as_text())
            }
        }
    }
}

/// An image from the clipboard, ready to attach. Decodes it: call it off the UI thread.
pub(crate) fn prepare_image(image: &gpui::Image) -> Result<Attachment, String> {
    use gpui::ImageFormat as F;
    let format = match image.format {
        F::Png => image::ImageFormat::Png,
        F::Jpeg => image::ImageFormat::Jpeg,
        F::Webp => image::ImageFormat::WebP,
        F::Gif => image::ImageFormat::Gif,
        F::Bmp => image::ImageFormat::Bmp,
        _ => return Err("Images of this kind cannot be attached.".into()),
    };
    let unreadable = |_| "The image on the clipboard could not be read.".to_owned();
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(&image.bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    reader.limits(limits);
    let (width, height, data) = if format == image::ImageFormat::Bmp {
        let decoded = reader.decode().map_err(unreadable)?;
        let mut png = std::io::Cursor::new(Vec::new());
        decoded
            .to_rgb8()
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(unreadable)?;
        (decoded.width(), decoded.height(), png.into_inner())
    } else {
        let (width, height) = reader.into_dimensions().map_err(unreadable)?;
        (width, height, image.bytes.clone())
    };
    if data.len() > MAX_IMAGE {
        return Err(format!(
            "The image is too large to send ({:.1} MB; at most {:.1} MB). Copy a smaller part.",
            data.len() as f64 / 1048576.,
            MAX_IMAGE as f64 / 1048576.
        ));
    }
    Ok(Attachment::Image {
        name: format!("Image {width}×{height}").into(),
        media_type: match format {
            image::ImageFormat::Jpeg => "image/jpeg",
            image::ImageFormat::WebP => "image/webp",
            image::ImageFormat::Gif => "image/gif",
            _ => "image/png",
        },
        data: data.into(),
    })
}

/// `path` relative to `root` with `/` between parts, or as it is when outside.
fn relative_name(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        _ => path.display().to_string(),
    }
}

/// A `file:` URI for an absolute path.
fn file_uri(path: &Path) -> String {
    url::Url::from_file_path(path)
        .map(String::from)
        .unwrap_or_else(|()| path.display().to_string())
}

/// The 1-based lines a selection of chars `start..end` covers in `rope`. A selection
/// ending at the very start of a line does not include that line.
pub(crate) fn selected_lines(rope: &text::Rope, start: usize, end: usize) -> RangeInclusive<usize> {
    let first = rope.char_to_line(start);
    let mut last = rope.char_to_line(end);
    if end > start && last > first && rope.line_to_char(last) == end {
        last -= 1;
    }
    first + 1..=last + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("C:\\work")
        } else {
            PathBuf::from("/work")
        }
    }

    #[test]
    fn files_are_named_from_the_folder_and_sent_as_links() {
        let path = root().join("src").join("main.rs");
        let file = Attachment::file(path.clone(), &root());
        assert_eq!(file.label(), "src/main.rs");
        let ContentBlock::ResourceLink { name, uri } = file.content_block(true) else {
            panic!("not a link");
        };
        assert_eq!(name, "src/main.rs");
        assert!(
            uri.starts_with("file:///") && uri.ends_with("/src/main.rs"),
            "{uri}"
        );
        assert!(file.as_text().contains("src/main.rs"));
    }

    #[test]
    fn selections_carry_their_text_and_lines() {
        let path = root().join("a.py");
        let sel = Attachment::selection(
            Some(path),
            "a.py",
            Some(&root()),
            3..=5,
            "Python",
            "x = 1".into(),
        )
        .unwrap();
        assert_eq!(sel.label(), "a.py:3-5");
        assert_eq!(
            sel.as_text(),
            "The user selected this text in a.py:3-5:\n```python\nx = 1\n```"
        );
        let ContentBlock::Resource { resource } = sel.content_block(true) else {
            panic!("not embedded");
        };
        assert!(resource.uri.ends_with("/a.py#L3-L5"), "{}", resource.uri);
        assert_eq!(resource.text.as_deref(), Some("x = 1"));
        // Without embedded context, the same as text.
        assert_eq!(sel.content_block(false), ContentBlock::text(sel.as_text()));

        let one = Attachment::selection(None, "Untitled-1", None, 7..=7, "Plain Text", "y".into())
            .unwrap();
        assert_eq!(one.label(), "Untitled-1:7");
        assert!(one.as_text().contains("```\ny\n```"));
    }

    #[test]
    fn selections_are_bounded() {
        let sel = |text: String| Attachment::selection(None, "t", None, 1..=1, "Rust", text);
        assert!(sel(String::new()).is_none());
        assert!(sel("a".repeat(MAX_SELECTION)).is_some());
        assert!(sel("a".repeat(MAX_SELECTION + 1)).is_none());
    }

    #[test]
    fn bitmaps_become_png_and_nonsense_is_refused() {
        let mut bmp = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(3, 2, image::Rgb([200, 10, 10]))
            .write_to(&mut bmp, image::ImageFormat::Bmp)
            .unwrap();
        let bmp = gpui::Image::from_bytes(gpui::ImageFormat::Bmp, bmp.into_inner());
        let attached = prepare_image(&bmp).unwrap();
        assert_eq!(attached.label(), "Image 3×2");
        let Attachment::Image {
            media_type, data, ..
        } = &attached
        else {
            panic!("{attached:?}");
        };
        assert_eq!(*media_type, "image/png");
        assert!(data.starts_with(b"\x89PNG"));

        let broken = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2, 3]);
        assert!(prepare_image(&broken).is_err());
        let vector = gpui::Image::from_bytes(gpui::ImageFormat::Svg, b"<svg/>".to_vec());
        assert!(prepare_image(&vector).is_err());
    }

    #[test]
    fn the_same_file_is_attached_once() {
        let a = Attachment::file(root().join("x"), &root());
        let b = Attachment::file(root().join("x"), &root());
        let c = Attachment::file(root().join("y"), &root());
        assert!(a.same_as(&b));
        assert!(!a.same_as(&c));
    }

    #[test]
    fn lines_of_a_selection() {
        let rope = text::Rope::from_str("one\ntwo\nthree\n");
        // "two\n": ends at the start of line 3, which is not included.
        assert_eq!(selected_lines(&rope, 4, 8), 2..=2);
        assert_eq!(selected_lines(&rope, 0, 9), 1..=3);
        assert_eq!(selected_lines(&rope, 5, 6), 2..=2);
    }
}
