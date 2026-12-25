//! Reading git's machine output about history: the stash list, a file's commits and
//! blame.

use crate::command::GitError;

/// At most this many stashes are listed (newest first).
pub const MAX_STASHES: usize = 1_000;

/// One entry of the stash list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// Its place in the list: `stash@{index}`.
    pub index: usize,
    /// The stash commit, to check the list did not change before acting on it.
    pub oid: String,
    /// When it was made (seconds since 1970).
    pub time: i64,
    /// "WIP on main: 1234abc Subject", or "On main: the message".
    pub message: String,
}

impl Stash {
    /// `stash@{index}`, the name git's stash commands take.
    pub fn name(&self) -> String {
        format!("stash@{{{}}}", self.index)
    }
}

/// The format [`parse_stashes`] reads (fields split by 0x1f, records by NUL).
pub const STASH_FORMAT: &str = "--format=%H%x1f%gd%x1f%ct%x1f%gs";

pub fn parse_stashes(out: &[u8]) -> Result<Vec<Stash>, GitError> {
    let bad = || GitError::Parse("stash list".into());
    let mut list = Vec::new();
    for record in out.split(|&b| b == 0) {
        let record = String::from_utf8_lossy(record);
        let record = record.trim_matches('\n');
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(4, '\x1f');
        let (Some(oid), Some(name), Some(time), Some(message)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(bad());
        };
        let index = name
            .strip_prefix("stash@{")
            .and_then(|n| n.strip_suffix('}'))
            .and_then(|n| n.parse().ok())
            .ok_or_else(bad)?;
        if !is_oid(oid) {
            return Err(bad());
        }
        list.push(Stash {
            index,
            oid: oid.to_string(),
            time: time.parse().map_err(|_| bad())?,
            message: message.to_string(),
        });
        if list.len() == MAX_STASHES {
            break;
        }
    }
    Ok(list)
}

/// A full object id (SHA-1 or SHA-256).
pub fn is_oid(text: &str) -> bool {
    (text.len() == 40 || text.len() == 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// At most this many commits are listed in a file's history.
pub const MAX_HISTORY: usize = 1_000;

/// The format [`parse_file_history`] reads, with `-z --name-status`.
pub const HISTORY_FORMAT: &str = "--format=%x1e%H%x1f%P%x1f%an%x1f%at%x1f%s";

/// A commit that changed a file, as `git log --follow` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCommit {
    pub oid: String,
    /// The first parent (none for a first commit).
    pub parent: Option<String>,
    pub author: String,
    /// When it was authored (seconds since 1970).
    pub time: i64,
    pub subject: String,
    /// What the commit did to the file: 'A'dded, 'M'odified, 'D'eleted, 'R'enamed...
    pub status: char,
    /// The file's path in this commit.
    pub path: crate::RepoPath,
    /// Its path in the parent, when the commit renamed or copied it.
    pub old_path: Option<crate::RepoPath>,
}

/// Reads `git log --follow -z --name-status` output in [`HISTORY_FORMAT`], for the
/// file at `path` now (newest commit first).
pub fn parse_file_history(out: &[u8], path: &crate::RepoPath) -> Result<Vec<FileCommit>, GitError> {
    let bad = |what: &str| GitError::Parse(format!("file history ({what})"));
    let mut list: Vec<FileCommit> = Vec::new();
    // The file's name at the commit being read: renames going back in time change it.
    let mut current = path.clone();
    let mut tokens = out.split(|&b| b == 0).peekable();
    while let Some(token) = tokens.next() {
        let token = token.strip_prefix(b"\n").unwrap_or(token);
        if token.is_empty() {
            continue;
        }
        if let Some(header) = token.strip_prefix(b"\x1e") {
            let header = String::from_utf8_lossy(header);
            let mut fields = header.splitn(5, '\x1f');
            let (Some(oid), Some(parents), Some(author), Some(time), Some(subject)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                return Err(bad("commit"));
            };
            if !is_oid(oid) {
                return Err(bad("commit id"));
            }
            list.push(FileCommit {
                oid: oid.to_string(),
                parent: parents.split(' ').find(|p| is_oid(p)).map(String::from),
                author: author.to_string(),
                time: time.parse().map_err(|_| bad("time"))?,
                subject: subject.to_string(),
                status: 'M',
                path: current.clone(),
                old_path: None,
            });
            if list.len() > MAX_HISTORY {
                list.pop();
                break;
            }
            continue;
        }
        // A status ("M", "R100"...), then one path, or two for a rename or copy.
        let Some(commit) = list.last_mut() else {
            return Err(bad("status before a commit"));
        };
        let status = char::from(token[0]);
        if !status.is_ascii_uppercase() {
            return Err(bad("status"));
        }
        let mut path_token = || {
            tokens
                .next()
                .filter(|t| !t.is_empty())
                .map(|t| crate::RepoPath(t.to_vec()))
                .ok_or_else(|| bad("path"))
        };
        commit.status = status;
        if matches!(status, 'R' | 'C') {
            let old = path_token()?;
            commit.path = path_token()?;
            commit.old_path = Some(old.clone());
            current = old;
        } else {
            commit.path = path_token()?;
            current = commit.path.clone();
        }
    }
    Ok(list)
}

/// A path as git prints it outside `-z` output: as is, or in double quotes with C
/// escapes when it has unusual characters. `None` if it is malformed or empty.
pub fn unquote_path(raw: &[u8]) -> Option<Vec<u8>> {
    let Some(inner) = raw.strip_prefix(b"\"") else {
        return (!raw.is_empty()).then(|| raw.to_vec());
    };
    let inner = inner.strip_suffix(b"\"")?;
    let mut out = Vec::with_capacity(inner.len());
    let mut bytes = inner.iter().copied();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let escaped = match bytes.next()? {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'"' => b'"',
            b'\\' => b'\\',
            first @ b'0'..=b'3' => {
                let mut value = u32::from(first - b'0');
                for _ in 0..2 {
                    let digit = bytes.next().filter(|d| (b'0'..=b'7').contains(d))?;
                    value = value * 8 + u32::from(digit - b'0');
                }
                u8::try_from(value).ok()?
            }
            _ => return None,
        };
        out.push(escaped);
    }
    (!out.is_empty()).then_some(out)
}

/// A commit that lines are blamed on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameCommit {
    pub oid: String,
    pub author: String,
    /// When it was authored (seconds since 1970).
    pub time: i64,
    /// The first line of its message.
    pub summary: String,
    /// The file's path in this commit.
    pub path: Option<crate::RepoPath>,
    /// The commit before it that had the file, and the file's path there (none when
    /// this commit added it).
    pub previous: Option<(String, crate::RepoPath)>,
}

impl BlameCommit {
    /// Lines not committed yet (changed in the file or only staged) are blamed on a
    /// commit whose id is all zeros.
    pub fn is_uncommitted(&self) -> bool {
        self.oid.bytes().all(|b| b == b'0')
    }
}

/// Who last changed each line of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    /// For each line (from 0), its commit in `commits`.
    pub lines: Vec<u32>,
}

/// Reads `git blame --porcelain` output.
pub fn parse_blame(out: &[u8]) -> Result<Blame, GitError> {
    let bad = |what: &str| GitError::Parse(format!("blame ({what})"));
    let mut blame = Blame::default();
    let mut by_oid: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut lines = out.split(|&b| b == b'\n').peekable();
    while let Some(header) = lines.next() {
        if header.is_empty() && lines.peek().is_none() {
            break;
        }
        // "<oid> <original line> <final line> [<lines in group>]"
        let header = std::str::from_utf8(header).map_err(|_| bad("header"))?;
        let mut parts = header.split(' ');
        let (Some(oid), Some(_), Some(final_line)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(bad("header"));
        };
        if !is_oid(oid) {
            return Err(bad("commit id"));
        }
        let final_line: usize = final_line.parse().map_err(|_| bad("line number"))?;
        let line = final_line
            .checked_sub(1)
            .ok_or_else(|| bad("line number"))?;
        let index = match by_oid.get(oid) {
            Some(&i) => i,
            None => {
                let i = u32::try_from(blame.commits.len()).map_err(|_| bad("too many commits"))?;
                by_oid.insert(oid.to_string(), i);
                blame.commits.push(BlameCommit {
                    oid: oid.to_string(),
                    author: String::new(),
                    time: 0,
                    summary: String::new(),
                    path: None,
                    previous: None,
                });
                i
            }
        };
        // Commit details (only the first time a commit appears), then the line itself
        // after a tab.
        loop {
            let Some(field) = lines.next() else {
                return Err(bad("missing line"));
            };
            if field.first() == Some(&b'\t') {
                break;
            }
            let commit = &mut blame.commits[index as usize];
            let split = field.iter().position(|&b| b == b' ');
            let (key, raw) = match split {
                Some(i) => (&field[..i], &field[i + 1..]),
                None => (field, &[][..]),
            };
            let value = || String::from_utf8_lossy(raw).into_owned();
            match key {
                b"author" => commit.author = value(),
                b"author-time" => commit.time = value().parse().unwrap_or(0),
                b"summary" => commit.summary = value(),
                b"filename" => commit.path = unquote_path(raw).map(crate::RepoPath),
                // "previous <oid> <path>"
                b"previous" => {
                    commit.previous = raw
                        .iter()
                        .position(|&b| b == b' ')
                        .filter(|&i| is_oid(&String::from_utf8_lossy(&raw[..i])))
                        .and_then(|i| {
                            let path = unquote_path(&raw[i + 1..])?;
                            Some((
                                String::from_utf8_lossy(&raw[..i]).into_owned(),
                                crate::RepoPath(path),
                            ))
                        })
                }
                _ => {}
            }
        }
        if blame.lines.len() <= line {
            // Lines come in order, but a group can be reported later than the lines
            // after it; fill the gap and set it when it arrives.
            if line > 50_000_000 {
                return Err(bad("line number"));
            }
            blame.lines.resize(line + 1, u32::MAX);
        }
        blame.lines[line] = index;
    }
    if blame.lines.contains(&u32::MAX) {
        return Err(bad("a line was not reported"));
    }
    Ok(blame)
}

/// How long ago `then` was, at `now` (seconds since 1970), in words.
pub fn relative_time(then: i64, now: i64) -> String {
    let secs = (now - then).max(0);
    let (n, unit) = match secs {
        s if s < 60 => return "just now".into(),
        s if s < 3_600 => (s / 60, "minute"),
        s if s < 86_400 => (s / 3_600, "hour"),
        s if s < 7 * 86_400 => (s / 86_400, "day"),
        s if s < 30 * 86_400 => (s / (7 * 86_400), "week"),
        s if s < 365 * 86_400 => (s / (30 * 86_400), "month"),
        s => (s / (365 * 86_400), "year"),
    };
    if n == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{n} {unit}s ago")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const Z: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn stashes_are_listed_with_their_place() {
        let out = format!(
            "{A}\x1fstash@{{0}}\x1f1700000000\x1fOn main: wip: a \x1f in it\0\n{B}\x1fstash@{{1}}\x1f1600000000\x1fWIP on main: abc first\0"
        );
        let list = parse_stashes(out.as_bytes()).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].index, 0);
        assert_eq!(list[0].message, "On main: wip: a \x1f in it");
        assert_eq!(list[1].name(), "stash@{1}");
        assert_eq!(list[1].time, 1_600_000_000);
        assert!(parse_stashes(b"nonsense").is_err());
        assert!(parse_stashes(b"").unwrap().is_empty());
    }

    #[test]
    fn blame_maps_every_line_to_its_commit() {
        let out = format!(
            "{A} 1 1 2\nauthor Ann\nauthor-mail <a@x>\nauthor-time 1700000000\nsummary First\nfilename f\n\tline one\n\
{A} 2 2\n\tline two\n\
{Z} 3 3 1\nauthor External file (--contents)\nauthor-time 1800000000\nsummary Version of f from f\nfilename f\n\t\n\
{B} 1 4 1\nauthor Bo\nauthor-time 1600000000\nsummary Second\nprevious {A} f\nfilename f\n\tauthor fake\n"
        );
        let blame = parse_blame(out.as_bytes()).unwrap();
        assert_eq!(blame.lines, vec![0, 0, 1, 2]);
        assert_eq!(blame.commits[0].author, "Ann");
        assert_eq!(blame.commits[0].summary, "First");
        assert!(blame.commits[1].is_uncommitted());
        assert!(!blame.commits[2].is_uncommitted());
        assert_eq!(blame.commits[2].time, 1_600_000_000);
        // A line's own text never reads as a field.
        assert_eq!(blame.commits[2].author, "Bo");
        assert_eq!(blame.commits[2].path.as_ref().unwrap().0, b"f");
        let (prev, prev_path) = blame.commits[2].previous.as_ref().unwrap();
        assert_eq!((prev.as_str(), prev_path.0.as_slice()), (A, &b"f"[..]));
        assert_eq!(blame.commits[0].previous, None);
        assert!(parse_blame(format!("{A} 1 1 1\nauthor x\n").as_bytes()).is_err());
        assert!(parse_blame(b"junk 1 1\n\tx\n").is_err());
        assert_eq!(parse_blame(b"").unwrap(), Blame::default());
    }

    #[test]
    fn quoted_paths_are_read() {
        assert_eq!(unquote_path(b"src/a b.rs").unwrap(), b"src/a b.rs");
        assert_eq!(unquote_path(b"\"tab\\there\"").unwrap(), b"tab\there");
        assert_eq!(unquote_path(b"\"a\\tb\\\"c\\\\\"").unwrap(), b"a\tb\"c\\");
        assert_eq!(
            unquote_path(b"\"caf\\303\\251\"").unwrap(),
            "caf\u{e9}".as_bytes()
        );
        assert_eq!(unquote_path(b"\"line\\nbreak\"").unwrap(), b"line\nbreak");
        for bad in [
            &b""[..],
            b"\"",
            b"\"open",
            b"\"bad\\q\"",
            b"\"oct\\39\"",
            b"\"\"",
        ] {
            assert_eq!(
                unquote_path(bad),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn file_history_follows_renames() {
        let c = |n: char| n.to_string().repeat(40);
        let out = format!(
            "\x1e{}\x1f{}\x1fT\x1f1797624389\x1ffour\0\nM\0b.txt\0\
\x1e{}\x1f{}\x1fT\x1f1797624389\x1frename it\0\nR100\0a.txt\0b.txt\0\
\x1e{}\x1f{}\x1fT\x1f1797624389\x1ftwo: a \x1f b\0\nM\0a.txt\0\
\x1e{}\x1f\x1fT\x1f1797624389\x1fone\0\nA\0a.txt\0",
            c('d'),
            c('c'),
            c('c'),
            c('b'),
            c('b'),
            c('a'),
            c('a')
        );
        let path = crate::RepoPath(b"b.txt".to_vec());
        let list = parse_file_history(out.as_bytes(), &path).unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].subject, "four");
        assert_eq!(list[0].parent.as_deref(), Some(c('c').as_str()));
        assert_eq!(list[1].status, 'R');
        assert_eq!(list[1].path.0, b"b.txt");
        assert_eq!(list[1].old_path.as_ref().unwrap().0, b"a.txt");
        assert_eq!(list[2].path.0, b"a.txt");
        assert_eq!(list[2].subject, "two: a \x1f b");
        assert_eq!(list[3].status, 'A');
        assert_eq!(list[3].parent, None);
        assert!(parse_file_history(b"\x1enot-an-id\x1f\x1fT\x1f1\x1fs\0", &path).is_err());
        assert!(parse_file_history(b"M\0x\0", &path).is_err());
        assert!(parse_file_history(b"", &path).unwrap().is_empty());
    }

    #[test]
    fn times_read_as_words() {
        assert_eq!(relative_time(100, 110), "just now");
        assert_eq!(relative_time(0, 60), "1 minute ago");
        assert_eq!(relative_time(0, 7_200), "2 hours ago");
        assert_eq!(relative_time(0, 3 * 86_400), "3 days ago");
        assert_eq!(relative_time(0, 15 * 86_400), "2 weeks ago");
        assert_eq!(relative_time(0, 400 * 86_400), "1 year ago");
        assert_eq!(relative_time(500, 100), "just now");
    }
}
