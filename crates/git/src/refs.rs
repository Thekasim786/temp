//! Branches: `git for-each-ref` over local and remote branches.

use crate::command::GitError;

/// At most this many branches are listed (newest first).
pub const MAX_BRANCHES: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    /// "main", or "origin/main" for a remote branch.
    pub name: String,
    pub remote: bool,
    /// HEAD is this branch.
    pub current: bool,
    pub upstream: Option<String>,
    /// The abbreviated commit it points at.
    pub commit: String,
    /// When that commit was made, in words ("2 days ago").
    pub when: String,
    /// That commit's first line.
    pub subject: String,
}

/// The arguments for the listing [`parse`] reads.
pub fn args() -> Vec<String> {
    vec![
        "for-each-ref".into(),
        "--sort=-committerdate".into(),
        format!("--count={MAX_BRANCHES}"),
        "--format=%(refname)%00%(objectname:short)%00%(upstream:short)%00%(HEAD)%00%(committerdate:relative)%00%(subject)".into(),
        "refs/heads".into(),
        "refs/remotes".into(),
    ]
}

pub fn parse(out: &[u8]) -> Result<Vec<Branch>, GitError> {
    let mut branches = Vec::new();
    for line in out.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<String> = line
            .split(|&b| b == 0)
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .collect();
        let [refname, commit, upstream, head, when, subject] = fields.as_slice() else {
            return Err(GitError::Parse("branch list".into()));
        };
        let (name, remote) = if let Some(name) = refname.strip_prefix("refs/heads/") {
            (name, false)
        } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
            // "origin/HEAD" only points at another remote branch.
            if name.ends_with("/HEAD") {
                continue;
            }
            (name, true)
        } else {
            continue;
        };
        branches.push(Branch {
            name: name.to_string(),
            remote,
            current: head == "*",
            upstream: (!upstream.is_empty()).then(|| upstream.clone()),
            commit: commit.clone(),
            when: when.clone(),
            subject: subject.clone(),
        });
        if branches.len() == MAX_BRANCHES {
            break;
        }
    }
    Ok(branches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_are_listed() {
        let out = b"refs/heads/main\0abc123\0origin/main\0*\x002 days ago\0Fix the thing\n\
refs/heads/feature/x\0def456\0\0 \x005 weeks ago\0Add x\n\
refs/remotes/origin/HEAD\0abc123\0\0 \x002 days ago\0Fix the thing\n\
refs/remotes/origin/main\0abc123\0\0 \x002 days ago\0Fix the thing\n";
        let list = parse(out).unwrap();
        assert_eq!(list.len(), 3);
        assert!(list[0].current && !list[0].remote);
        assert_eq!(list[0].upstream.as_deref(), Some("origin/main"));
        assert_eq!(list[1].name, "feature/x");
        assert_eq!(list[1].upstream, None);
        assert!(!list[1].current);
        assert_eq!(
            (list[2].name.as_str(), list[2].remote),
            ("origin/main", true)
        );
        assert!(parse(b"refs/heads/x\0only two\n").is_err());
    }
}
