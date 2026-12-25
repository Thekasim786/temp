//! Reading the index's copy of files, for the change bars: `cat-file --batch-check`
//! with `:<path>` names (the index's version of each path) gives each object and its
//! size, then `cat-file --batch` reads the objects that are small enough.

use std::collections::HashMap;

use crate::RepoPath;
use crate::command::GitError;

/// An object in git's store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub oid: String,
    pub size: u64,
}

/// The stdin asking for the index's version of each path: `:<path>` per line, and the
/// indexes of the paths asked for. Paths with a line break cannot be asked for this
/// way and are left out.
pub fn index_input(paths: &[RepoPath]) -> (Vec<u8>, Vec<usize>) {
    let mut input = Vec::new();
    let mut asked = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        if path.0.contains(&b'\n') || path.0.contains(&b'\r') {
            continue;
        }
        input.push(b':');
        input.extend_from_slice(&path.0);
        input.push(b'\n');
        asked.push(i);
    }
    (input, asked)
}

/// The stdin asking for `path` at each of `revs` ("" is the index, "HEAD" the last
/// commit): `<rev>:<path>` per line. `None` if the path has a line break.
pub fn versions_input(path: &RepoPath, revs: &[&str]) -> Option<Vec<u8>> {
    if path.0.contains(&b'\n') || path.0.contains(&b'\r') {
        return None;
    }
    let mut input = Vec::new();
    for rev in revs {
        input.extend_from_slice(rev.as_bytes());
        input.push(b':');
        input.extend_from_slice(&path.0);
        input.push(b'\n');
    }
    Some(input)
}

/// Parses `cat-file --batch-check` output: one line per object asked for, in order;
/// `None` for one that is missing or not a file's contents.
pub fn parse_check(out: &[u8]) -> Result<Vec<Option<Object>>, GitError> {
    let mut found = Vec::new();
    for line in out.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(line);
        // "<oid> <type> <size>", or "<name> missing" / "<name> ambiguous", where the
        // name may contain spaces: the fields are taken from the end.
        let mut parts = text.rsplitn(3, ' ');
        let (last, middle, first) = (parts.next(), parts.next(), parts.next());
        found.push(match (first, middle, last) {
            (Some(oid), Some("blob"), Some(size)) if is_hex(oid.as_bytes()) => {
                let size = size
                    .parse()
                    .map_err(|_| GitError::Parse("object size".into()))?;
                Some(Object {
                    oid: oid.to_string(),
                    size,
                })
            }
            _ => None,
        });
    }
    Ok(found)
}

/// The stdin for `cat-file --batch`: one object per line.
pub fn object_input<'a>(oids: impl IntoIterator<Item = &'a String>) -> Vec<u8> {
    let mut input = Vec::new();
    for oid in oids {
        input.extend_from_slice(oid.as_bytes());
        input.push(b'\n');
    }
    input
}

/// Parses `cat-file --batch`: "<oid> <type> <size>\n<content>\n" per object.
pub fn parse_objects(mut out: &[u8]) -> Result<HashMap<String, Vec<u8>>, GitError> {
    let bad = || GitError::Parse("object contents".into());
    let mut objects = HashMap::new();
    while !out.is_empty() {
        let end = out.iter().position(|&b| b == b'\n').ok_or_else(bad)?;
        let header = String::from_utf8_lossy(&out[..end]).into_owned();
        out = &out[end + 1..];
        let mut parts = header.split(' ');
        let oid = parts.next().ok_or_else(bad)?.to_string();
        let kind = parts.next().ok_or_else(bad)?;
        if kind == "missing" || kind == "ambiguous" {
            continue;
        }
        let size: usize = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
        if out.len() < size + 1 || out[size] != b'\n' {
            return Err(bad());
        }
        if kind == "blob" {
            objects.insert(oid, out[..size].to_vec());
        }
        out = &out[size + 1..];
    }
    Ok(objects)
}

fn is_hex(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(u8::is_ascii_hexdigit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_versions_and_objects_are_read() {
        let paths = [
            RepoPath(b"src/main.rs".to_vec()),
            RepoPath(b"bad\nname".to_vec()),
            RepoPath(b"a b.txt".to_vec()),
        ];
        let (input, asked) = index_input(&paths);
        assert_eq!(input, b":src/main.rs\n:a b.txt\n");
        assert_eq!(asked, vec![0, 2]);
        let found = parse_check(b"aaaa blob 12\n:a b.txt missing\n").unwrap();
        assert_eq!(
            found,
            vec![
                Some(Object {
                    oid: "aaaa".into(),
                    size: 12
                }),
                None
            ]
        );
        assert!(parse_check(b"aaaa blob big\n").is_err());

        let objects = parse_objects(b"aaaa blob 5\nhello\nbbbb missing\ncccc blob 0\n\n").unwrap();
        assert_eq!(objects["aaaa"], b"hello");
        assert_eq!(objects["cccc"], b"");
        assert!(!objects.contains_key("bbbb"));
        // Truncated contents are an error, not a short file.
        assert!(parse_objects(b"aaaa blob 50\nhello\n").is_err());
    }
}
