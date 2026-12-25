//! The text buffer: a rope plus everything needed to load it from and save it to disk
//! without damaging the file: its encoding, byte-order mark and line endings round-trip,
//! saves are atomic, and changes made by other programs are detected.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, bail};
use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use ropey::Rope;

/// How much of a file is checked for NUL bytes to recognize binary files.
const BINARY_SNIFF_LEN: usize = 8192;

/// Largest file that can be opened. Loading briefly needs a few times this much memory
/// (the bytes, the decoded text, the rope), so the limit keeps a mistaken open of a
/// huge log or dump from taking the machine down.
pub const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// Cloning is cheap: the copy shares the text's pieces.
#[derive(Clone)]
pub struct Document {
    pub rope: Rope,
    pub path: Option<PathBuf>,
    pub dirty: bool,
    /// The file used "\r\n" line endings. Internally everything is "\n";
    /// this flag converts back on save.
    pub crlf: bool,
    /// The file had both "\r\n" and "\n" endings. Saving writes the majority style everywhere.
    pub mixed_line_endings: bool,
    /// The file's text encoding, used again on save.
    pub encoding: &'static Encoding,
    /// The file started with a byte-order mark, written again on save.
    pub bom: bool,
    /// Some bytes were not valid in `encoding` and were replaced on load, so writing
    /// the text back to the same file would damage it. Saving there is refused.
    pub lossy: bool,
    /// The file on disk as of the last load or save, to notice changes by other programs.
    pub disk_state: Option<DiskState>,
    /// Tab name for a document without a path (instead of "Untitled").
    pub display_name: Option<String>,
}

/// How a document's text is written as bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub encoding: &'static Encoding,
    /// Starts with a byte-order mark.
    pub bom: bool,
    /// Lines end with "\r\n".
    pub crlf: bool,
}

/// Size and modification time of a file: cheap to read, and they change on every write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskState {
    len: u64,
    modified: Option<SystemTime>,
}

impl DiskState {
    /// The current state of the file at `path`, or `None` if there is no file.
    pub fn read(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    /// The size, and the time in nanoseconds since 1970: for keeping it in a file.
    pub fn to_parts(self) -> (u64, Option<u64>) {
        let since_1970 = |time: SystemTime| time.duration_since(SystemTime::UNIX_EPOCH).ok();
        let nanos = self.modified.and_then(since_1970);
        (self.len, nanos.and_then(|d| d.as_nanos().try_into().ok()))
    }

    /// The state [`Self::to_parts`] was called on. (Not for times it can't express,
    /// before 1970 or after 2554: the result then differs from every file's, which
    /// asks before overwriting once too often rather than never.)
    pub fn from_parts(len: u64, modified: Option<u64>) -> Self {
        let modified = modified
            .and_then(|nanos| SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(nanos)));
        Self { len, modified }
    }
}

/// How the file on disk compares with the document's last load or save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskStatus {
    Unchanged,
    /// Another program wrote to the file.
    Modified,
    /// The file was deleted (or renamed away).
    Deleted,
}

impl Document {
    pub fn empty() -> Self {
        Self {
            rope: Rope::new(),
            path: None,
            dirty: false,
            crlf: cfg!(windows),
            mixed_line_endings: false,
            encoding: UTF_8,
            bom: false,
            lossy: false,
            disk_state: None,
            display_name: None,
        }
    }

    /// An unsaved document with `text`, named `name`, for generated content such as the
    /// default keyboard shortcuts. Starts clean, so closing it never asks to save.
    pub fn scratch(name: &str, text: impl Into<Rope>) -> Self {
        Self {
            rope: text.into(),
            display_name: Some(name.to_string()),
            crlf: false,
            ..Self::empty()
        }
    }

    /// Opens `path`. A path that does not exist yet becomes an empty document
    /// that will be created on first save, like other editors do.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_as(path, None)
    }

    /// [`Self::open`], with the encoding to use when the file has no byte-order mark
    /// (which always says it); `None` finds it out.
    pub fn open_as(path: &Path, encoding: Option<&'static Encoding>) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self {
                path: Some(path.to_path_buf()),
                ..Self::empty()
            });
        }
        let len = fs::metadata(path)?.len();
        if len > MAX_FILE_BYTES {
            bail!(too_large(len));
        }
        // Read through a limit as well: the file may grow while it is read.
        let mut bytes = Vec::with_capacity(len as usize);
        File::open(path)?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            bail!(too_large(bytes.len() as u64));
        }
        let disk_state = DiskState::read(path);
        let mut doc = Self::from_bytes_as(&bytes, encoding)?;
        doc.path = Some(path.to_path_buf());
        doc.disk_state = disk_state;
        Ok(doc)
    }

    /// Decodes file contents: byte-order mark first, then UTF-8, then a statistical guess.
    pub fn from_bytes(bytes: &[u8]) -> anyhow::Result<Self> {
        Self::from_bytes_as(bytes, None)
    }

    fn from_bytes_as(bytes: &[u8], known: Option<&'static Encoding>) -> anyhow::Result<Self> {
        let (encoding, bom, body) = match (Encoding::for_bom(bytes), known) {
            (Some((encoding, bom_len)), _) => (encoding, true, &bytes[bom_len..]),
            (None, Some(encoding)) => (encoding, false, bytes),
            (None, None) if std::str::from_utf8(bytes).is_ok() => (UTF_8, false, bytes),
            (None, None) => {
                if bytes[..bytes.len().min(BINARY_SNIFF_LEN)].contains(&0) {
                    bail!("it looks like a binary file");
                }
                let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
                detector.feed(bytes, true);
                (detector.guess(None, Utf8Detection::Allow), false, bytes)
            }
        };
        let (text, lossy) = encoding.decode_without_bom_handling(body);

        // Counted with memchr, and the text is only copied to drop "\r" when it has some.
        let raw = text.as_bytes();
        let lf_count = memchr::memchr_iter(b'\n', raw).count();
        let crlf_count = memchr::memchr_iter(b'\r', raw)
            .filter(|&i| raw.get(i + 1) == Some(&b'\n'))
            .count();
        let lf_only_count = lf_count - crlf_count;
        let rope = if crlf_count == 0 {
            Rope::from_str(&text)
        } else {
            Rope::from_str(&text.replace("\r\n", "\n"))
        };
        Ok(Self {
            rope,
            crlf: crlf_count > lf_only_count,
            mixed_line_endings: crlf_count > 0 && lf_only_count > 0,
            encoding,
            bom,
            lossy,
            ..Self::empty()
        })
    }

    /// The bytes to write: line endings, encoding and byte-order mark as the file had them.
    fn to_bytes(&self) -> anyhow::Result<Vec<u8>> {
        encode_text(&self.rope.to_string(), self.encoding, self.bom, self.crlf)
    }

    pub fn save_to(&mut self, path: &Path) -> anyhow::Result<()> {
        if self.lossy && self.path.as_deref() == Some(path) {
            bail!(
                "it was opened with bytes that are not valid {}, and saving would replace them. \
                 Use Save As to write a copy",
                self.encoding.name()
            );
        }
        let bytes = self.to_bytes()?;
        write_atomically(path, &bytes)?;
        self.path = Some(path.to_path_buf());
        self.dirty = false;
        // The file now holds exactly this text.
        self.lossy = false;
        self.mixed_line_endings = false;
        self.disk_state = DiskState::read(path);
        Ok(())
    }

    /// Whether another program changed or deleted the file since the last load or save.
    pub fn disk_status(&self) -> DiskStatus {
        let Some(path) = &self.path else {
            return DiskStatus::Unchanged;
        };
        match (self.disk_state, DiskState::read(path)) {
            (Some(_), None) => DiskStatus::Deleted,
            (known, current) if known == current => DiskStatus::Unchanged,
            _ => DiskStatus::Modified,
        }
    }

    pub fn format(&self) -> Format {
        Format {
            encoding: self.encoding,
            bom: self.bom,
            crlf: self.crlf,
        }
    }

    /// How the text is written from the next save on. Fails, changing nothing, if
    /// the encoding can't represent it.
    pub fn set_format(&mut self, format: Format) -> anyhow::Result<()> {
        if format.encoding != self.encoding {
            encode_text(&self.rope.to_string(), format.encoding, false, false)?;
        }
        self.encoding = format.encoding;
        self.bom = format.bom;
        self.crlf = format.crlf;
        Ok(())
    }

    /// The encoding's display name, e.g. "UTF-8", "UTF-8 with BOM", "windows-1252".
    pub fn encoding_label(&self) -> String {
        if self.bom && self.encoding == UTF_8 {
            "UTF-8 with BOM".into()
        } else {
            self.encoding.name().into()
        }
    }

    pub fn file_name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.display_name.clone())
            .unwrap_or_else(|| "Untitled".into())
    }
}

/// Replaces the file at `path` with `bytes` so that a crash or a full disk leaves either the
/// old file or the new one, never a truncated mix: write a temporary file in the same
/// directory, flush it to disk, then rename it over the original.
/// `text` ("\n" line endings) as file bytes: "\r\n" endings with `crlf`, in
/// `encoding`, with a byte-order mark when `bom` is set. Fails if the text has chars the
/// encoding cannot represent.
pub fn encode_text(
    text: &str,
    encoding: &'static Encoding,
    bom: bool,
    crlf: bool,
) -> anyhow::Result<Vec<u8>> {
    let text: std::borrow::Cow<str> = if crlf {
        text.replace('\n', "\r\n").into()
    } else {
        text.into()
    };
    let mut bytes = Vec::with_capacity(text.len() + 3);
    if encoding == UTF_16LE || encoding == UTF_16BE {
        // encoding_rs only decodes UTF-16; encode it by hand.
        let little_endian = encoding == UTF_16LE;
        for unit in std::iter::once(0xFEFF)
            .filter(|_| bom)
            .chain(text.encode_utf16())
        {
            let pair = if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            };
            bytes.extend_from_slice(&pair);
        }
        return Ok(bytes);
    }
    if bom && encoding == UTF_8 {
        bytes.extend_from_slice(b"\xEF\xBB\xBF");
    }
    let (encoded, _, unmappable) = encoding.encode(&text);
    if unmappable {
        bail!(
            "it contains characters that {} cannot represent",
            encoding.name()
        );
    }
    bytes.extend_from_slice(&encoded);
    Ok(bytes)
}

/// A new file next to the one called `name`. No two writes share one, even of the same file
/// at the same moment, and nothing that is there is written to: it may be a link.
/// `private`: readable by the user alone (on Unix), for a file whose own permissions are
/// applied afterwards.
fn temporary_beside(dir: &Path, name: &str, private: bool) -> io::Result<(PathBuf, File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut tries = 0;
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let process = std::process::id();
        let path = dir.join(format!(".{name}.knurl-{process}-{count}.tmp"));
        let mut options = File::options();
        options.write(true).create_new(true);
        // Only the user can read it until it gets the original's permissions: a private
        // file's new text is never readable by others in between.
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private; // Windows gives a new file the folder's permissions.
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            // Left behind by a process with this number that was ended while it wrote.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            Err(err) => return Err(err),
        }
    }
}

/// The file to replace when `path` is saved: what a symbolic link points to, so that a link
/// stays a link, and with the name written as it is on disk.
fn file_behind(path: &Path) -> anyhow::Result<PathBuf> {
    for _ in 0..20 {
        let Ok(file) = fs::canonicalize(path) else {
            // A new file.
            return Ok(path.to_path_buf());
        };
        // Windows opens the file and then asks for its name. If it was replaced in between,
        // that is the name of the deleted one, in a folder nobody may write to.
        if file.symlink_metadata().is_ok() {
            return Ok(file);
        }
    }
    bail!("another program keeps replacing the file")
}

/// Renames `from` to `to`, replacing it. On Windows another program that has either file open
/// for a moment (a virus scanner, the search index) makes that fail, so it is tried again for
/// about a sixth of a second before the error counts.
pub fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    // Windows refuses one of two renames to the same name at the same moment.
    static RENAMES: Mutex<()> = Mutex::new(());
    let mut wait = Duration::from_millis(5);
    loop {
        let result = {
            let _one = RENAMES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            fs::rename(from, to)
        };
        match result {
            Err(err) if is_held_open(&err) && wait <= Duration::from_millis(80) => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            result => return result,
        }
    }
}

/// Whether `err` is what Windows says about a file that another program has open:
/// ERROR_ACCESS_DENIED or ERROR_SHARING_VIOLATION.
fn is_held_open(err: &io::Error) -> bool {
    cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32))
}

/// The bytes of the file at `path`, if it has at most `most`: `None` if it has more,
/// whatever its size said a moment before (it can grow meanwhile). Reads at most one byte
/// past the limit.
pub fn read_at_most(path: &Path, most: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(most.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= most).then_some(bytes))
}

/// Replaces the content of `path` in one step: whoever reads it gets the old or the new
/// one, also after a crash.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let target = file_behind(path)?;
    if let Ok(meta) = fs::metadata(&target)
        && meta.permissions().readonly()
    {
        bail!("the file is read-only");
    }
    let name = target.file_name().context("not a file path")?;
    let dir = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let exists = target.symlink_metadata().is_ok();
    let (temp, mut file) = temporary_beside(dir, &name.to_string_lossy(), exists)?;

    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Keep the original's permissions (for example the executable bit on scripts).
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(&target) {
            fs::set_permissions(&temp, meta.permissions())?;
        }
        rename_over(&temp, &target)?;
        // Make the rename itself durable.
        #[cfg(unix)]
        if let Ok(dir) = File::open(dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(result?)
}

/// Text of `line` without its trailing newline.
pub fn line_text(rope: &Rope, line: usize) -> String {
    let mut text = rope.line(line).to_string();
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

/// Length of `line` in chars, without its trailing newline.
pub fn line_len(rope: &Rope, line: usize) -> usize {
    let slice = rope.line(line);
    let n = slice.len_chars();
    if n > 0 && slice.char(n - 1) == '\n' {
        n - 1
    } else {
        n
    }
}

/// Converts a char index into (line, column), both zero-based.
pub fn line_col(rope: &Rope, char_idx: usize) -> (usize, usize) {
    let line = rope.char_to_line(char_idx);
    (line, char_idx - rope.line_to_char(line))
}

/// Converts (line, column) into a char index, clamping both to the document.
pub fn char_at(rope: &Rope, line: usize, col: usize) -> usize {
    let line = line.min(rope.len_lines() - 1);
    rope.line_to_char(line) + col.min(line_len(rope, line))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punct,
}

fn class(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::Space
    } else if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// Start of the word before `idx` (Ctrl+Left).
pub fn word_left(rope: &Rope, mut idx: usize) -> usize {
    while idx > 0 && class(rope.char(idx - 1)) == CharClass::Space {
        idx -= 1;
    }
    if idx == 0 {
        return 0;
    }
    let c = class(rope.char(idx - 1));
    while idx > 0 && class(rope.char(idx - 1)) == c {
        idx -= 1;
    }
    idx
}

/// End of the word after `idx` (Ctrl+Right).
pub fn word_right(rope: &Rope, mut idx: usize) -> usize {
    let len = rope.len_chars();
    while idx < len && class(rope.char(idx)) == CharClass::Space {
        idx += 1;
    }
    if idx == len {
        return len;
    }
    let c = class(rope.char(idx));
    while idx < len && class(rope.char(idx)) == c {
        idx += 1;
    }
    idx
}

/// The word (or run of same-class chars) around `idx`, for double-click.
pub fn word_range(rope: &Rope, idx: usize) -> std::ops::Range<usize> {
    let len = rope.len_chars();
    let probe = if idx < len && rope.char(idx) != '\n' {
        idx
    } else if idx > 0 {
        idx - 1
    } else {
        return idx..idx;
    };
    let c = class(rope.char(probe));
    let mut start = probe;
    while start > 0 && rope.char(start - 1) != '\n' && class(rope.char(start - 1)) == c {
        start -= 1;
    }
    let mut end = probe;
    while end < len && rope.char(end) != '\n' && class(rope.char(end)) == c {
        end += 1;
    }
    start..end
}

fn too_large(len: u64) -> String {
    const MB: u64 = 1024 * 1024;
    format!(
        "it is too large to open ({} MB; the limit is {} MB)",
        len.div_ceil(MB),
        MAX_FILE_BYTES / MB
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty directory for one test.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("knurl-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Opens `bytes` from a file, saves it unchanged, and returns what was written.
    fn round_trip(name: &str, bytes: &[u8]) -> (Document, Vec<u8>) {
        let dir = temp_dir(name);
        let path = dir.join("file.txt");
        fs::write(&path, bytes).unwrap();
        let mut doc = Document::open(&path).unwrap();
        doc.save_to(&path).unwrap();
        let written = fs::read(&path).unwrap();
        let _ = fs::remove_dir_all(&dir);
        (doc, written)
    }

    /// A saved file keeps its permissions, and its new text is never in a file others
    /// can read meanwhile (review finding: the file beside it had the default ones).
    #[cfg(unix)]
    #[test]
    fn a_private_file_stays_private_when_saved() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("private");
        let path = dir.join("secret.txt");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (temp, _) = temporary_beside(&dir, "secret.txt", true).unwrap();
        assert_eq!(
            fs::metadata(&temp).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_file(&temp);
        write_atomically(&path, b"new").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_of_one_file_at_the_same_moment_do_not_mix() {
        let dir = temp_dir("same-moment");
        let path = dir.join("a.txt");
        let texts: Vec<Vec<u8>> = (0..8u8).map(|n| vec![b'a' + n; 20_000]).collect();
        std::thread::scope(|scope| {
            for text in &texts {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..40 {
                        write_atomically(path, text).unwrap();
                    }
                });
            }
        });
        assert!(texts.contains(&fs::read(&path).unwrap()));
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "nothing is left behind"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_another_program_holds_for_a_moment_is_still_saved() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("held");
        let path = dir.join("a.txt");
        fs::write(&path, "old").unwrap();
        // Lets others read and write, but not replace the file.
        let hold = || {
            File::options()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&path)
                .unwrap()
        };

        let held = hold();
        assert!(write_atomically(&path, b"new").is_err(), "it does give up");
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        drop(held);

        let held = hold();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                drop(held);
            });
            write_atomically(&path, b"new").unwrap();
        });
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lone_carriage_returns_are_text_not_line_breaks() {
        let doc = Document::from_bytes(b"a\rb\r\nc\r").unwrap();
        assert_eq!(doc.rope.to_string(), "a\rb\nc\r");
        assert!(doc.crlf && !doc.mixed_line_endings);
        assert!(too_large(MAX_FILE_BYTES + 1).contains("the limit is 512 MB"));
    }

    #[test]
    fn an_encoding_can_be_said_and_changed() {
        // The same bytes: a guess can only be wrong for one of the two.
        let bytes = b"caf\xe9 \xef\xf0\xe8";
        let (western, cyrillic) = (encoding_rs::WINDOWS_1252, encoding_rs::WINDOWS_1251);
        let read = |encoding| Document::from_bytes_as(bytes, Some(encoding)).unwrap();
        assert!(read(western).rope.to_string().starts_with("caf\u{e9}"));
        let mut doc = read(cyrillic);
        assert!(doc.rope.to_string().ends_with("\u{43f}\u{440}\u{438}"));
        assert_eq!(doc.to_bytes().unwrap(), bytes);

        let before = doc.format();
        let to = |encoding, bom| Format {
            encoding,
            bom,
            ..before
        };
        assert!(doc.set_format(to(western, false)).is_err());
        assert_eq!(doc.format(), before);
        doc.set_format(to(UTF_16LE, true)).unwrap();
        let again = Document::from_bytes(&doc.to_bytes().unwrap()).unwrap();
        assert_eq!((again.rope, again.encoding), (doc.rope, UTF_16LE));
        // The mark in the file wins over what is said.
        let marked = Document::from_bytes_as(b"\xEF\xBB\xBFa", Some(western)).unwrap();
        assert_eq!((marked.encoding, marked.bom), (UTF_8, true));
    }

    #[test]
    fn encodings_round_trip() {
        let utf8_bom = b"\xEF\xBB\xBFh\xC3\xA9llo\r\nworld\r\n";
        let (doc, written) = round_trip("utf8-bom", utf8_bom);
        assert_eq!(doc.encoding_label(), "UTF-8 with BOM");
        assert!(doc.crlf);
        assert_eq!(written, utf8_bom);

        let utf16le = b"\xFF\xFEh\x00i\x00\n\x00";
        let (doc, written) = round_trip("utf16", utf16le);
        assert_eq!(doc.encoding, UTF_16LE);
        assert_eq!(doc.rope.to_string(), "hi\n");
        assert_eq!(written, utf16le);

        // "café crème" in windows-1252: not valid UTF-8.
        let latin = b"caf\xE9 cr\xE8me, d\xE9j\xE0 vu, na\xEFve fa\xE7ade\n";
        let (doc, written) = round_trip("latin", latin);
        assert_eq!(doc.encoding.name(), "windows-1252");
        assert!(!doc.lossy);
        assert!(doc.rope.to_string().starts_with("café"));
        assert_eq!(written, latin);
    }

    #[test]
    fn binary_files_are_refused() {
        assert!(Document::from_bytes(b"\x00\x01\x02\xFF\xFEnot text").is_err());
        // NUL bytes in valid UTF-8 round-trip, so they are allowed.
        assert!(Document::from_bytes(b"a\x00b").is_ok());
    }

    #[test]
    fn mixed_line_endings_use_the_majority() {
        let doc = Document::from_bytes(b"a\r\nb\r\nc\n").unwrap();
        assert!(doc.crlf);
        assert!(doc.mixed_line_endings);
        assert_eq!(doc.rope.to_string(), "a\nb\nc\n");
        let doc = Document::from_bytes(b"a\nb\n").unwrap();
        assert!(!doc.crlf && !doc.mixed_line_endings);
    }

    #[test]
    fn unencodable_text_is_not_saved() {
        let dir = temp_dir("unencodable");
        let path = dir.join("file.txt");
        fs::write(&path, b"caf\xE9 cr\xE8me d\xE9j\xE0\n").unwrap();
        let mut doc = Document::open(&path).unwrap();
        doc.rope.insert(0, "日本 ");
        assert!(doc.save_to(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"caf\xE9 cr\xE8me d\xE9j\xE0\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_changes_are_detected() {
        let dir = temp_dir("disk-status");
        let path = dir.join("file.txt");
        fs::write(&path, "one\n").unwrap();
        let mut doc = Document::open(&path).unwrap();
        assert_eq!(doc.disk_status(), DiskStatus::Unchanged);
        fs::write(&path, "two, longer\n").unwrap();
        assert_eq!(doc.disk_status(), DiskStatus::Modified);
        doc.save_to(&path).unwrap();
        assert_eq!(doc.disk_status(), DiskStatus::Unchanged);
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\n");
        fs::remove_file(&path).unwrap();
        assert_eq!(doc.disk_status(), DiskStatus::Deleted);
        // The temporary file from the atomic save is gone.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn line_helpers_strip_newlines() {
        let rope = Rope::from_str("ab\ncd\n");
        assert_eq!(rope.len_lines(), 3);
        assert_eq!(line_text(&rope, 0), "ab");
        assert_eq!(line_len(&rope, 1), 2);
        assert_eq!(line_len(&rope, 2), 0);
        assert_eq!(line_col(&rope, 4), (1, 1));
        assert_eq!(char_at(&rope, 1, 99), 5);
    }

    #[test]
    fn word_motion() {
        let rope = Rope::from_str("let foo_bar = 1;");
        assert_eq!(word_right(&rope, 0), 3);
        assert_eq!(word_right(&rope, 3), 11);
        assert_eq!(word_left(&rope, 11), 4);
        assert_eq!(word_range(&rope, 6), 4..11);
    }
}
