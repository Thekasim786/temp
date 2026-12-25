//! `git status --porcelain=v2 -z --branch`: the branch and every changed file.

use crate::RepoPath;
use crate::command::GitError;

/// At most this many changed files are kept (a huge untracked folder would otherwise
/// fill memory and the list); the rest are counted.
pub const MAX_ENTRIES: usize = 10_000;

/// What happened to a file, on one side (staged or not).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    /// A file became a link, or the other way round.
    TypeChanged,
    Untracked,
}

impl Kind {
    /// The letter Source Control shows.
    pub fn letter(self) -> char {
        match self {
            Kind::Added => 'A',
            Kind::Modified => 'M',
            Kind::Deleted => 'D',
            Kind::Renamed => 'R',
            Kind::Copied => 'C',
            Kind::TypeChanged => 'T',
            Kind::Untracked => 'U',
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            b'A' => Kind::Added,
            b'M' => Kind::Modified,
            b'D' => Kind::Deleted,
            b'R' => Kind::Renamed,
            b'C' => Kind::Copied,
            b'T' => Kind::TypeChanged,
            _ => return None,
        })
    }
}

/// Which sides of a merge conflict changed the file (git's XY codes for unmerged).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Conflict {
    BothModified,
    BothAdded,
    BothDeleted,
    AddedByUs,
    AddedByThem,
    DeletedByUs,
    DeletedByThem,
}

impl Conflict {
    fn from_xy(xy: &[u8]) -> Option<Self> {
        Some(match xy {
            b"UU" => Conflict::BothModified,
            b"AA" => Conflict::BothAdded,
            b"DD" => Conflict::BothDeleted,
            b"AU" => Conflict::AddedByUs,
            b"UA" => Conflict::AddedByThem,
            b"DU" => Conflict::DeletedByUs,
            b"UD" => Conflict::DeletedByThem,
            _ => return None,
        })
    }

    pub fn describe(self) -> &'static str {
        match self {
            Conflict::BothModified => "changed on both sides",
            Conflict::BothAdded => "added on both sides",
            Conflict::BothDeleted => "deleted on both sides",
            Conflict::AddedByUs => "added here",
            Conflict::AddedByThem => "added by the other side",
            Conflict::DeletedByUs => "deleted here",
            Conflict::DeletedByThem => "deleted by the other side",
        }
    }
}

/// One changed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: RepoPath,
    /// Where a renamed or copied file came from.
    pub orig: Option<RepoPath>,
    /// The change in the index (staged), if any.
    pub staged: Option<Kind>,
    /// The change in the working tree not yet staged, if any (untracked files too).
    pub unstaged: Option<Kind>,
    pub conflict: Option<Conflict>,
    /// A submodule rather than a file.
    pub submodule: bool,
}

/// What HEAD is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    /// Detached at this commit (abbreviated).
    Detached(String),
    /// A branch with no commits yet.
    Unborn(String),
}

impl Head {
    /// The name shown in the status bar.
    pub fn label(&self) -> &str {
        match self {
            Head::Branch(name) | Head::Unborn(name) | Head::Detached(name) => name,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub head: Head,
    /// The commit HEAD is at (none before the first commit).
    pub head_oid: Option<String>,
    pub upstream: Option<String>,
    /// Commits ahead of and behind the upstream.
    pub ahead: u32,
    pub behind: u32,
    pub entries: Vec<Entry>,
    /// Changed files beyond [`MAX_ENTRIES`], not listed.
    pub omitted: usize,
    /// A rebase stopped (on conflicts) and waits to be continued or aborted. Not in
    /// git's status output: set from [`crate::repo::rebase_in_progress`].
    pub rebasing: bool,
    /// The branch being rebased, when known (HEAD is detached meanwhile).
    pub rebase_branch: Option<String>,
}

/// The arguments for the status command this module reads.
pub const ARGS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "-z",
    "--branch",
    "--untracked-files=all",
    "--ignore-submodules=dirty",
];

/// Parses the output of [`ARGS`].
pub fn parse(out: &[u8]) -> Result<Status, GitError> {
    let bad = |what: &str| GitError::Parse(format!("status: {what}"));
    let mut status = Status {
        head: Head::Detached(String::new()),
        head_oid: None,
        upstream: None,
        ahead: 0,
        behind: 0,
        entries: Vec::new(),
        omitted: 0,
        rebasing: false,
        rebase_branch: None,
    };
    let mut oid = String::new();
    let mut head_name: Option<String> = None;
    let mut records = out.split(|&b| b == 0);
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let (kind, rest) = (record[0], record.get(2..).unwrap_or_default());
        let entry = match kind {
            b'#' => {
                let text = String::from_utf8_lossy(rest);
                if let Some(v) = text.strip_prefix("branch.oid ") {
                    oid = v.to_string();
                } else if let Some(v) = text.strip_prefix("branch.head ") {
                    head_name = (v != "(detached)").then(|| v.to_string());
                } else if let Some(v) = text.strip_prefix("branch.upstream ") {
                    status.upstream = Some(v.to_string());
                } else if let Some(v) = text.strip_prefix("branch.ab ") {
                    let mut parts = v.split(' ');
                    status.ahead = parts
                        .next()
                        .and_then(|a| a.strip_prefix('+')?.parse().ok())
                        .unwrap_or(0);
                    status.behind = parts
                        .next()
                        .and_then(|b| b.strip_prefix('-')?.parse().ok())
                        .unwrap_or(0);
                }
                continue;
            }
            b'1' => {
                // XY sub mH mI mW hH hI path
                let fields = fields(rest, 8).ok_or_else(|| bad("changed entry"))?;
                changed(fields[0], fields[1], fields[7], None)
            }
            b'2' => {
                // XY sub mH mI mW hH hI Xscore path, then the original path.
                let fields = fields(rest, 9).ok_or_else(|| bad("renamed entry"))?;
                let orig = records.next().ok_or_else(|| bad("rename without origin"))?;
                changed(fields[0], fields[1], fields[8], Some(orig))
            }
            b'u' => {
                // XY sub m1 m2 m3 mW h1 h2 h3 path
                let fields = fields(rest, 10).ok_or_else(|| bad("unmerged entry"))?;
                Entry {
                    path: RepoPath(fields[9].to_vec()),
                    orig: None,
                    staged: None,
                    unstaged: None,
                    conflict: Some(Conflict::from_xy(fields[0]).ok_or_else(|| bad("conflict"))?),
                    submodule: fields[1].first() == Some(&b'S'),
                }
            }
            b'?' => Entry {
                path: RepoPath(rest.to_vec()),
                orig: None,
                staged: None,
                unstaged: Some(Kind::Untracked),
                conflict: None,
                submodule: false,
            },
            // Ignored files ('!') are not asked for; anything else is skipped.
            _ => continue,
        };
        if entry.path.0.is_empty() {
            return Err(bad("empty path"));
        }
        if status.entries.len() < MAX_ENTRIES {
            status.entries.push(entry);
        } else {
            status.omitted += 1;
        }
    }
    status.head_oid = crate::history::is_oid(&oid).then(|| oid.clone());
    status.head = match head_name {
        Some(name) if oid == "(initial)" => Head::Unborn(name),
        Some(name) => Head::Branch(name),
        None => Head::Detached(oid.chars().take(8).collect()),
    };
    Ok(status)
}

/// The first `n` space-separated fields; the last one takes the rest (a path may
/// contain spaces).
fn fields(rest: &[u8], n: usize) -> Option<Vec<&[u8]>> {
    let parts: Vec<&[u8]> = rest.splitn(n, |&b| b == b' ').collect();
    (parts.len() == n).then_some(parts)
}

fn changed(xy: &[u8], sub: &[u8], path: &[u8], orig: Option<&[u8]>) -> Entry {
    let side = |code: Option<&u8>| code.and_then(|&c| Kind::from_code(c));
    Entry {
        path: RepoPath(path.to_vec()),
        orig: orig.map(|o| RepoPath(o.to_vec())),
        staged: side(xy.first()),
        unstaged: side(xy.get(1)),
        conflict: None,
        submodule: sub.first() == Some(&b'S'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> RepoPath {
        RepoPath(s.as_bytes().to_vec())
    }

    #[test]
    fn branch_and_changes_are_read() {
        let out = b"# branch.oid 1234567890abcdef\0# branch.head main\0\
# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaaa bbbb src/main.rs\0\
1 A. N... 000000 100644 100644 0000 cccc new file.txt\0\
1 MD N... 100644 100644 000000 aaaa bbbb gone.rs\0\
2 R. N... 100644 100644 100644 aaaa aaaa R100 renamed.rs\0old name.rs\0\
u UU N... 100644 100644 100644 100644 a b c conflict.rs\0\
? untracked/a b.txt\0";
        let status = parse(out).unwrap();
        assert_eq!(status.head, Head::Branch("main".into()));
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        let e = &status.entries;
        assert_eq!(e.len(), 6);
        assert_eq!(
            (e[0].path.clone(), e[0].staged, e[0].unstaged),
            (p("src/main.rs"), None, Some(Kind::Modified))
        );
        assert_eq!(
            (e[1].path.clone(), e[1].staged),
            (p("new file.txt"), Some(Kind::Added))
        );
        assert_eq!(
            (e[2].staged, e[2].unstaged),
            (Some(Kind::Modified), Some(Kind::Deleted))
        );
        assert_eq!(e[3].orig, Some(p("old name.rs")));
        assert_eq!(e[3].staged, Some(Kind::Renamed));
        assert_eq!(e[4].conflict, Some(Conflict::BothModified));
        assert_eq!(
            (e[5].path.clone(), e[5].unstaged),
            (p("untracked/a b.txt"), Some(Kind::Untracked))
        );
    }

    #[test]
    fn unborn_and_detached_heads() {
        let status = parse(b"# branch.oid (initial)\0# branch.head main\0").unwrap();
        assert_eq!(status.head, Head::Unborn("main".into()));
        let status = parse(b"# branch.oid 0123456789ab\0# branch.head (detached)\0").unwrap();
        assert_eq!(status.head, Head::Detached("01234567".into()));
    }

    #[test]
    fn bad_and_huge_output() {
        assert!(parse(b"1 .M N... 100644\0").is_err());
        assert!(parse(b"2 R. N... 100644 100644 100644 a a R100 x").is_err());
        let mut out = Vec::new();
        for i in 0..MAX_ENTRIES + 5 {
            out.extend_from_slice(format!("? f{i}\0").as_bytes());
        }
        let status = parse(&out).unwrap();
        assert_eq!(status.entries.len(), MAX_ENTRIES);
        assert_eq!(status.omitted, 5);
    }
}
