//! One unsaved document in a file of its own: a line of JSON saying what it is, then
//! its text. Each file says everything about itself, so that whatever else is missing
//! or damaged, the text can still be found and read (with any editor, if it must be).

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use encoding_rs::Encoding;
use serde::{Deserialize, Serialize};
use text::{DiskState, Document, Rope};

/// Text over this size is not backed up: writing it again and again would keep the disk
/// busy. Closing the window asks about such a file instead.
pub const MAX_BACKUP_BYTES: usize = 64 * 1024 * 1024;
/// The first line is far shorter.
const MAX_HEADER_BYTES: usize = 256 * 1024;
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    encoding: String,
    #[serde(default)]
    bom: bool,
    #[serde(default)]
    crlf: bool,
    #[serde(default)]
    mixed_line_endings: bool,
    #[serde(default)]
    lossy: bool,
    /// The file as it was when it was last read: size and time in nanoseconds since
    /// 1970. A file that is different now was changed by another program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk: Option<(u64, Option<u64>)>,
}

/// Writes `doc` to the new file `path`, down to the disk.
pub(crate) fn write(path: &Path, doc: &Document) -> anyhow::Result<()> {
    ensure!(
        doc.rope.len_bytes() <= MAX_BACKUP_BYTES,
        "it is over {} MB",
        MAX_BACKUP_BYTES / (1024 * 1024)
    );
    let header = Header {
        version: VERSION,
        path: doc.path.clone(),
        name: doc.display_name.clone(),
        encoding: doc.encoding.name().into(),
        bom: doc.bom,
        crlf: doc.crlf,
        mixed_line_endings: doc.mixed_line_endings,
        lossy: doc.lossy,
        disk: doc.disk_state.map(|state| state.to_parts()),
    };
    let mut file = BufWriter::new(crate::private_file(path)?);
    serde_json::to_writer(&mut file, &header)?;
    file.write_all(b"\n")?;
    // Piece by piece: the text is never in memory a second time.
    for chunk in doc.rope.chunks() {
        file.write_all(chunk.as_bytes())?;
    }
    file.into_inner()
        .map_err(|err| err.into_error())?
        .sync_all()?;
    Ok(())
}

pub(crate) fn read(path: &Path) -> anyhow::Result<Document> {
    let limit = (MAX_BACKUP_BYTES + MAX_HEADER_BYTES) as u64;
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "it is too large");
    let end = bytes[..bytes.len().min(MAX_HEADER_BYTES)]
        .iter()
        .position(|&b| b == b'\n')
        .context("its first line is missing")?;
    let header: Header = serde_json::from_slice(&bytes[..end])?;
    if header.version != VERSION {
        bail!("another version of the program wrote it");
    }
    let encoding = Encoding::for_label_no_replacement(header.encoding.as_bytes())
        .context("its encoding is unknown")?;
    let text = std::str::from_utf8(&bytes[end + 1..])?;
    Ok(Document {
        rope: Rope::from_str(text),
        path: header.path.filter(|p| p.is_absolute()),
        dirty: true,
        crlf: header.crlf,
        mixed_line_endings: header.mixed_line_endings,
        encoding,
        bom: header.bom,
        lossy: header.lossy,
        disk_state: header
            .disk
            .map(|(len, modified)| DiskState::from_parts(len, modified)),
        display_name: header.name,
    })
}
