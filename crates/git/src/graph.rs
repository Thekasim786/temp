//! The commit graph: commits as `git log` lists them, the refs that point at them,
//! what one commit changed, and where each commit and line goes on screen.
//!
//! The layout is computed one commit at a time as pages arrive ([`Layout::push`]), so
//! a long history never has to be read whole. Lanes keep their column for as long as
//! they live (a free column is reused), so lines never jump sideways.

use std::collections::HashMap;

use crate::RepoPath;
use crate::command::GitError;
use crate::history::is_oid;

/// Commits read per page.
pub const GRAPH_PAGE: usize = 1_000;
/// At most this many commits are shown.
pub const MAX_GRAPH_COMMITS: usize = 50_000;
/// At most this many refs are read (branches, remote branches and tags).
pub const MAX_REFS: usize = 5_000;
/// At most this many files are listed for one commit.
pub const MAX_COMMIT_FILES: usize = 5_000;

/// The format [`parse_log`] reads: one line per commit, fields split by NUL, the
/// subject (free text) last.
pub const LOG_FORMAT: &str = "--format=%x1e%H%x00%P%x00%at%x00%an%x00%s";

/// One commit of the graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphCommit {
    pub oid: String,
    /// First parent first; empty for a first commit.
    pub parents: Vec<String>,
    /// When it was authored (seconds since 1970).
    pub time: i64,
    pub author: String,
    pub subject: String,
}

/// Reads `git log` output in [`LOG_FORMAT`].
pub fn parse_log(out: &[u8]) -> Result<Vec<GraphCommit>, GitError> {
    let bad = |what: &str| GitError::Parse(format!("commit graph ({what})"));
    let mut list = Vec::new();
    for line in out.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Some(line) = line.strip_prefix(b"\x1e") else {
            return Err(bad("line"));
        };
        let mut fields = line.splitn(5, |&b| b == 0);
        let (Some(oid), Some(parents), Some(time), Some(author), Some(subject)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(bad("fields"));
        };
        let oid = String::from_utf8_lossy(oid).into_owned();
        if !is_oid(&oid) {
            return Err(bad("commit id"));
        }
        let parents = String::from_utf8_lossy(parents);
        let parents: Vec<String> = parents
            .split(' ')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect();
        if parents.iter().any(|p| !is_oid(p)) {
            return Err(bad("parent id"));
        }
        list.push(GraphCommit {
            oid,
            parents,
            time: String::from_utf8_lossy(time)
                .parse()
                .map_err(|_| bad("time"))?,
            author: String::from_utf8_lossy(author).into_owned(),
            subject: String::from_utf8_lossy(subject).into_owned(),
        });
    }
    Ok(list)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    /// The branch HEAD is on (or "HEAD" itself when detached).
    Head,
    Branch,
    Remote,
    Tag,
}

/// A name pointing at a commit, shown beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRef {
    /// "main", "origin/main", "v1.0".
    pub name: String,
    pub kind: RefKind,
}

/// The arguments for the listing [`parse_refs`] reads.
pub fn refs_args() -> Vec<String> {
    vec![
        "for-each-ref".into(),
        format!("--count={MAX_REFS}"),
        // The commit a ref points at (an annotated tag's own object is not one: its
        // `*objectname` is), whether it is HEAD's branch, and its full name.
        "--format=%(objectname)%00%(*objectname)%00%(HEAD)%00%(refname)".into(),
        "refs/heads".into(),
        "refs/remotes".into(),
        "refs/tags".into(),
    ]
}

/// Reads [`refs_args`] output: the refs at each commit, HEAD's branch first.
pub fn parse_refs(out: &[u8]) -> Result<HashMap<String, Vec<GraphRef>>, GitError> {
    let mut refs: HashMap<String, Vec<GraphRef>> = HashMap::new();
    for line in out.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<String> = line
            .split(|&b| b == 0)
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .collect();
        let [object, peeled, head, refname] = fields.as_slice() else {
            return Err(GitError::Parse("refs".into()));
        };
        let oid = if peeled.is_empty() { object } else { peeled };
        if !is_oid(oid) {
            return Err(GitError::Parse("ref target".into()));
        }
        let (name, kind) = if let Some(n) = refname.strip_prefix("refs/heads/") {
            let kind = if head == "*" {
                RefKind::Head
            } else {
                RefKind::Branch
            };
            (n, kind)
        } else if let Some(n) = refname.strip_prefix("refs/remotes/") {
            // "origin/HEAD" only says which remote branch is the default.
            if n.ends_with("/HEAD") {
                continue;
            }
            (n, RefKind::Remote)
        } else if let Some(n) = refname.strip_prefix("refs/tags/") {
            (n, RefKind::Tag)
        } else {
            continue;
        };
        let list = refs.entry(oid.clone()).or_default();
        list.push(GraphRef {
            name: name.to_string(),
            kind,
        });
        list.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    }
    Ok(refs)
}

/// A file one commit changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    /// 'A'dded, 'M'odified, 'D'eleted, 'R'enamed, 'C'opied, 'T'ype changed.
    pub status: char,
    /// Its path in the commit (for a deletion: the path it had).
    pub path: RepoPath,
    /// Its path in the parent, for a rename or copy.
    pub old_path: Option<RepoPath>,
}

/// Reads `git diff-tree -z --name-status` output; also whether the list was cut at
/// [`MAX_COMMIT_FILES`].
pub fn parse_name_status(out: &[u8]) -> Result<(Vec<ChangedFile>, bool), GitError> {
    let bad = |what: &str| GitError::Parse(format!("changed files ({what})"));
    let mut files = Vec::new();
    let mut tokens = out.split(|&b| b == 0);
    while let Some(token) = tokens.next() {
        let token = token.strip_prefix(b"\n").unwrap_or(token);
        if token.is_empty() {
            continue;
        }
        let status = char::from(token[0]);
        if !status.is_ascii_uppercase() {
            return Err(bad("status"));
        }
        let mut path = || {
            tokens
                .next()
                .filter(|t| !t.is_empty())
                .map(|t| RepoPath(t.to_vec()))
                .ok_or_else(|| bad("path"))
        };
        let file = if matches!(status, 'R' | 'C') {
            let old = path()?;
            ChangedFile {
                status,
                path: path()?,
                old_path: Some(old),
            }
        } else {
            ChangedFile {
                status,
                path: path()?,
                old_path: None,
            }
        };
        if files.len() == MAX_COMMIT_FILES {
            return Ok((files, true));
        }
        files.push(file);
    }
    Ok((files, false))
}

// ---------------------------------------------------------------------- layout

/// A line drawn in a commit's row. Columns are lane numbers; colors are indexes the
/// view maps onto its palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// A lane that goes on past this commit: top to bottom in one column.
    Through { lane: u16, color: u16 },
    /// A lane that ends at this commit: from its column at the top to the dot.
    Into { from: u16, color: u16 },
    /// From the dot down to the lane of one of its parents.
    Out { to: u16, color: u16 },
}

/// Where a commit and its lines go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRow {
    pub lane: u16,
    pub color: u16,
    pub edges: Vec<Edge>,
    /// How many columns the row uses (its widest lane + 1).
    pub width: u16,
}

impl GraphRow {
    /// The lanes still going at the bottom of the row (to draw below it, as through
    /// lines in rows that are not commits).
    pub fn continuing(&self) -> Vec<(u16, u16)> {
        let mut lanes: Vec<(u16, u16)> = self
            .edges
            .iter()
            .filter_map(|e| match *e {
                Edge::Through { lane, color } => Some((lane, color)),
                Edge::Out { to, color } => Some((to, color)),
                Edge::Into { .. } => None,
            })
            .collect();
        lanes.sort_unstable();
        lanes.dedup_by_key(|l| l.0);
        lanes
    }
}

/// The lanes open after the commits pushed so far.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    /// Each column: the commit expected there next, and the lane's color.
    lanes: Vec<Option<(String, u16)>>,
    next_color: u16,
}

impl Layout {
    /// Places the next commit. Commits must come children first (`--date-order` or
    /// `--topo-order`), or a lane would wait for a commit already placed.
    pub fn push(&mut self, commit: &GraphCommit) -> GraphRow {
        let mut edges = Vec::new();
        let expected = self.lanes.iter().position(|l| is(l, &commit.oid));
        let (lane, color) = match expected {
            Some(i) => (i, self.lanes[i].as_ref().map_or(0, |l| l.1)),
            None => {
                let color = self.new_color();
                (self.free_lane(), color)
            }
        };
        for (i, slot) in self.lanes.iter_mut().enumerate() {
            match slot {
                Some((oid, c)) if *oid == commit.oid => {
                    edges.push(Edge::Into {
                        from: col(i),
                        color: *c,
                    });
                    *slot = None;
                }
                Some((_, c)) => edges.push(Edge::Through {
                    lane: col(i),
                    color: *c,
                }),
                None => {}
            }
        }
        for (k, parent) in commit.parents.iter().enumerate() {
            // A parent another lane already waits for: join that lane.
            if let Some(j) = self.lanes.iter().position(|l| is(l, parent)) {
                let c = self.lanes[j].as_ref().map_or(0, |l| l.1);
                edges.push(Edge::Out {
                    to: col(j),
                    color: c,
                });
                continue;
            }
            // The first parent carries on in the commit's own lane and color; others
            // start lanes of their own.
            let (j, c) = if k == 0 && self.lanes.get(lane).is_none_or(Option::is_none) {
                (lane, color)
            } else {
                (self.free_lane(), self.new_color())
            };
            if j == self.lanes.len() {
                self.lanes.push(None);
            }
            self.lanes[j] = Some((parent.clone(), c));
            edges.push(Edge::Out {
                to: col(j),
                color: c,
            });
        }
        while self.lanes.last().is_some_and(Option::is_none) {
            self.lanes.pop();
        }
        let width = edges
            .iter()
            .map(|e| match *e {
                Edge::Through { lane, .. } => lane,
                Edge::Into { from, .. } => from,
                Edge::Out { to, .. } => to,
            })
            .chain([col(lane)])
            .max()
            .unwrap_or(0)
            + 1;
        GraphRow {
            lane: col(lane),
            color,
            edges,
            width,
        }
    }

    fn free_lane(&self) -> usize {
        self.lanes
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.lanes.len())
    }

    fn new_color(&mut self) -> u16 {
        let c = self.next_color;
        self.next_color = self.next_color.wrapping_add(1);
        c
    }
}

fn is(slot: &Option<(String, u16)>, oid: &str) -> bool {
    slot.as_ref().is_some_and(|(o, _)| o == oid)
}

/// A column as stored in a row; more lanes than this cannot be open at once (each
/// needs a commit still to come, and far fewer are ever shown).
fn col(i: usize) -> u16 {
    u16::try_from(i).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> String {
        format!("{:040x}", n)
    }

    fn commit(n: u8, parents: &[u8]) -> GraphCommit {
        GraphCommit {
            oid: oid(n),
            parents: parents.iter().map(|&p| oid(p)).collect(),
            time: 0,
            author: String::new(),
            subject: String::new(),
        }
    }

    #[test]
    fn log_is_read() {
        let mut out = Vec::new();
        out.extend_from_slice(b"\x1e");
        out.extend_from_slice(oid(2).as_bytes());
        out.push(0);
        out.extend_from_slice(format!("{} {}", oid(1), oid(3)).as_bytes());
        out.extend_from_slice(b"\x001700000000\x00Ada\x00Merge \x00 odd\n\x1e");
        out.extend_from_slice(oid(1).as_bytes());
        out.extend_from_slice(b"\x00\x001600000000\x00Bob\x00First\n");
        let list = parse_log(&out).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].parents, vec![oid(1), oid(3)]);
        // NUL in the subject stays in it.
        assert_eq!(list[0].subject, "Merge \0 odd");
        assert_eq!(list[1].parents, Vec::<String>::new());
        assert_eq!(list[1].author, "Bob");
        assert!(parse_log(b"not a commit\n").is_err());
        assert!(parse_log(b"\x1eabc\x00\x001\x00a\x00s\n").is_err());
    }

    #[test]
    fn refs_are_read() {
        let mut out = Vec::new();
        let line = |object: &str, peeled: &str, head: &str, name: &str| {
            format!("{object}\0{peeled}\0{head}\0{name}\n")
        };
        out.extend_from_slice(line(&oid(1), "", "*", "refs/heads/main").as_bytes());
        out.extend_from_slice(line(&oid(1), "", " ", "refs/remotes/origin/main").as_bytes());
        out.extend_from_slice(line(&oid(1), "", " ", "refs/remotes/origin/HEAD").as_bytes());
        // An annotated tag: its own object, then the commit it names.
        out.extend_from_slice(line(&oid(9), &oid(2), " ", "refs/tags/v1").as_bytes());
        let refs = parse_refs(&out).unwrap();
        let at1 = &refs[&oid(1)];
        assert_eq!(at1.len(), 2);
        assert_eq!((at1[0].name.as_str(), at1[0].kind), ("main", RefKind::Head));
        assert_eq!(at1[1].kind, RefKind::Remote);
        assert_eq!(refs[&oid(2)][0].name, "v1");
        assert!(!refs.contains_key(&oid(9)));
        assert!(parse_refs(b"x\0y\n").is_err());
    }

    #[test]
    fn changed_files_are_read() {
        let out = b"M\0src/a.rs\0R087\0old.rs\0new.rs\0A\0b.txt\0";
        let (files, cut) = parse_name_status(out).unwrap();
        assert!(!cut);
        assert_eq!(files.len(), 3);
        assert_eq!(files[1].status, 'R');
        assert_eq!(files[1].old_path, Some(RepoPath(b"old.rs".to_vec())));
        assert_eq!(files[1].path, RepoPath(b"new.rs".to_vec()));
        assert!(parse_name_status(b"M\0").is_err());
        assert!(parse_name_status(b"x\0a\0").is_err());
    }

    #[test]
    fn a_straight_history_is_one_lane() {
        let mut layout = Layout::default();
        let rows: Vec<GraphRow> = [commit(3, &[2]), commit(2, &[1]), commit(1, &[])]
            .iter()
            .map(|c| layout.push(c))
            .collect();
        assert!(rows.iter().all(|r| r.lane == 0 && r.width == 1));
        assert_eq!(rows[0].edges, vec![Edge::Out { to: 0, color: 0 }]);
        assert_eq!(
            rows[1].edges,
            vec![
                Edge::Into { from: 0, color: 0 },
                Edge::Out { to: 0, color: 0 }
            ]
        );
        assert_eq!(rows[2].edges, vec![Edge::Into { from: 0, color: 0 }]);
        assert!(layout.lanes.is_empty());
    }

    #[test]
    fn a_merge_opens_a_lane_that_closes_at_the_fork() {
        // 4 merges 3 (main) and 2 (side); both come from 1.
        let mut layout = Layout::default();
        let merge = layout.push(&commit(4, &[3, 2]));
        assert_eq!(merge.lane, 0);
        assert_eq!(
            merge.edges,
            vec![Edge::Out { to: 0, color: 0 }, Edge::Out { to: 1, color: 1 }]
        );
        let main = layout.push(&commit(3, &[1]));
        assert_eq!(main.lane, 0);
        assert!(main.edges.contains(&Edge::Through { lane: 1, color: 1 }));
        let side = layout.push(&commit(2, &[1]));
        assert_eq!(side.lane, 1);
        // 1 is already awaited in lane 0: the side lane joins it.
        assert!(side.edges.contains(&Edge::Out { to: 0, color: 0 }));
        assert_eq!(side.continuing(), vec![(0, 0)]);
        let fork = layout.push(&commit(1, &[]));
        assert_eq!(fork.lane, 0);
        assert_eq!(fork.width, 1);
        assert!(layout.lanes.is_empty());
    }

    #[test]
    fn branch_tips_get_their_own_lanes_and_free_ones_are_reused() {
        let mut layout = Layout::default();
        // Two branch tips nobody points at yet.
        let a = layout.push(&commit(5, &[3]));
        let b = layout.push(&commit(4, &[3]));
        assert_eq!((a.lane, b.lane), (0, 1));
        assert_ne!(a.color, b.color);
        // b's first parent is already awaited in lane 0, so lane 1 closes.
        assert!(b.edges.contains(&Edge::Out {
            to: 0,
            color: a.color
        }));
        let c = layout.push(&commit(3, &[]));
        assert_eq!(c.lane, 0);
        // A new tip reuses column 0 once it is free.
        let d = layout.push(&commit(9, &[8]));
        assert_eq!(d.lane, 0);
    }
}
