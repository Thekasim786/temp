//! A file's encoding and line endings: what the status bar shows, and changing it.

use editor::Editor;
use encoding_rs::Encoding;
use gpui::{Context, Entity, Window};

use super::Workspace;
use super::refactor::QuickPurpose;
use crate::quick_input::{ListItem, Pick};

/// Every encoding offered: its name in the status bar, whether it is written with a
/// byte-order mark, and who uses it. UTF-16 always gets the mark: without it, nothing
/// tells such a file from a program.
const ENCODINGS: &[(&Encoding, bool, &str)] = &[
    (encoding_rs::UTF_8, false, "what nearly everything uses"),
    (encoding_rs::UTF_8, true, "with a byte-order mark"),
    (encoding_rs::UTF_16LE, true, "Windows"),
    (encoding_rs::UTF_16BE, true, "older Macs and Java"),
    (encoding_rs::WINDOWS_1252, false, "Western European"),
    (encoding_rs::ISO_8859_15, false, "Western European"),
    (
        encoding_rs::MACINTOSH,
        false,
        "Western European, older Macs",
    ),
    (encoding_rs::WINDOWS_1250, false, "Central European"),
    (encoding_rs::ISO_8859_2, false, "Central European"),
    (encoding_rs::WINDOWS_1251, false, "Cyrillic"),
    (encoding_rs::KOI8_R, false, "Cyrillic, Russian"),
    (encoding_rs::KOI8_U, false, "Cyrillic, Ukrainian"),
    (encoding_rs::IBM866, false, "Cyrillic, DOS"),
    (encoding_rs::WINDOWS_1253, false, "Greek"),
    (encoding_rs::WINDOWS_1254, false, "Turkish"),
    (encoding_rs::WINDOWS_1255, false, "Hebrew"),
    (encoding_rs::WINDOWS_1256, false, "Arabic"),
    (encoding_rs::WINDOWS_1257, false, "Baltic"),
    (encoding_rs::WINDOWS_1258, false, "Vietnamese"),
    (encoding_rs::WINDOWS_874, false, "Thai"),
    (encoding_rs::GB18030, false, "Chinese, simplified"),
    (encoding_rs::GBK, false, "Chinese, simplified"),
    (encoding_rs::BIG5, false, "Chinese, traditional"),
    (encoding_rs::SHIFT_JIS, false, "Japanese"),
    (encoding_rs::EUC_JP, false, "Japanese"),
    (encoding_rs::EUC_KR, false, "Korean"),
];

/// Those that make a difference for reading: a byte-order mark is noticed by itself.
fn offered(reopen: bool) -> Vec<&'static (&'static Encoding, bool, &'static str)> {
    let marked_twin = |e: &(&Encoding, bool, &str)| e.1 && e.0 == encoding_rs::UTF_8;
    (ENCODINGS.iter())
        .filter(|e| !(reopen && marked_twin(e)))
        .collect()
}

fn item(index: usize, label: String, detail: String) -> ListItem {
    ListItem {
        label: label.into(),
        detail: detail.into(),
        tag: None,
        pick: Pick::Item(index),
    }
}

impl Workspace {
    fn editor_for(&mut self, what: &str, cx: &mut Context<Self>) -> Option<Entity<Editor>> {
        let Some(editor) = self.active_editor(cx) else {
            self.show_message(format!("Open a file to change its {what}."), cx);
            return None;
        };
        let why = editor.read(cx).buffer().read(cx).why_read_only();
        if let Some(why) = why {
            self.show_message(why.into(), cx);
            return None;
        }
        Some(editor)
    }

    /// The list behind the encoding in the status bar.
    pub(super) fn encoding_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor_for("encoding", cx) else {
            return;
        };
        let now = editor.read(cx).doc(cx).encoding_label();
        // A file never saved can't be read again.
        if editor.read(cx).doc(cx).path.is_none() {
            return self.encoding_list(editor, false, window, cx);
        }
        let items = vec![
            item(
                0,
                "Reopen with Encoding".into(),
                "when the text looks wrong".into(),
            ),
            item(
                1,
                "Save with Encoding".into(),
                "the same text, written differently".into(),
            ),
        ];
        self.open_quick_list(items, format!("Encoding: {now}"), window, cx);
        self.quick_purpose = Some(QuickPurpose::EncodingUse(editor));
    }

    pub(super) fn encoding_list(
        &mut self,
        editor: Entity<Editor>,
        reopen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let format = editor.read(cx).doc(cx).format();
        let items = (offered(reopen).into_iter().enumerate())
            .map(|(i, (encoding, bom, who))| {
                let current = *encoding == format.encoding && (reopen || *bom == format.bom);
                let mark = *bom && *encoding == encoding_rs::UTF_8;
                item(
                    i,
                    format!("{}{}", encoding.name(), if mark { " with BOM" } else { "" }),
                    match (current, mark) {
                        (true, _) => "current".into(),
                        (false, true) => "some Windows programs want it".into(),
                        (false, false) => (*who).into(),
                    },
                )
            })
            .collect();
        let title = match reopen {
            true => "Read the file again as",
            false => "Save the file as",
        };
        self.open_quick_list(items, title.into(), window, cx);
        self.quick_purpose = Some(QuickPurpose::Encoding { editor, reopen });
    }

    /// The list behind the line endings in the status bar.
    pub(super) fn line_endings_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor_for("line endings", cx) else {
            return;
        };
        let crlf = editor.read(cx).doc(cx).crlf;
        let detail = |this: bool, who: &str| match this {
            true => "current".to_owned(),
            false => who.to_owned(),
        };
        let items = vec![
            item(
                0,
                "LF".into(),
                detail(!crlf, "Linux, macOS and most projects"),
            ),
            item(1, "CRLF".into(), detail(crlf, "Windows")),
        ];
        let title = "Line endings, from the next save on".to_owned();
        self.open_quick_list(items, title, window, cx);
        self.quick_purpose = Some(QuickPurpose::LineEndings(editor));
    }
}

/// Row `index` of the list was picked.
pub(super) fn use_encoding(
    editor: &Entity<Editor>,
    index: usize,
    reopen: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(&&(encoding, bom, _)) = offered(reopen).get(index) else {
        return;
    };
    editor.update(cx, |editor, cx| match reopen {
        true => editor.reopen_as(encoding, window, cx),
        false => {
            let crlf = editor.doc(cx).crlf;
            let format = text::Format {
                encoding,
                bom,
                crlf,
            };
            editor.save_as_format(format, window, cx);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_encoding_offered_can_be_written_and_found_again() {
        for (encoding, bom, _) in ENCODINGS {
            let bytes = text::encode_text("plain\n", encoding, *bom, false).unwrap();
            let doc = text::Document::from_bytes(&bytes).unwrap();
            assert_eq!(doc.rope.to_string(), "plain\n", "{}", encoding.name());
        }
        assert_eq!(offered(true).len() + 1, offered(false).len());
    }
}
