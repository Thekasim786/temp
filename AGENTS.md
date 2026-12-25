# For AI agents and reviewers working in this repository

**Reviewing?** Read [docs/REVIEW_GUIDE.md](docs/REVIEW_GUIDE.md) first. Reviewers are
read-only: do not edit code, docs, settings or git state. Write findings as one Markdown
file in `review/inbox/`, in the format the guide gives. The maintainer reviews each one
and applies what holds up.

**Changing code** (the maintainer's sessions only): the rules in [CLAUDE.md](CLAUDE.md)
are mandatory, and every commit needs `cargo fmt --all`, `cargo clippy --workspace
--all-targets -- -D warnings`, `cargo test --workspace` and
`bash script/check-dependency-rules.sh` to pass.
