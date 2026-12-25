# Reviewing Knurl

This is a temporary snapshot of Knurl, a native Rust code editor, shared for code
review. It is not the project's final repository.

Read [AGENTS.md](AGENTS.md) and [docs/REVIEW_GUIDE.md](docs/REVIEW_GUIDE.md) first: they
have the map of the code, the security boundaries, the performance rules and what is
already known (don't report those).

Review for security holes, correctness bugs, data loss and performance problems. Don't
rewrite code. For each finding give: file and line, what is wrong, a concrete case that
breaks it, how bad it is, and a suggested fix, in the format of section 9 of the guide.
Start with the areas in section 8 of the guide, in that order.

Check before you report: follow each path to its end and read the tests next to it, since
many checks happen one layer up. Mark a finding "unsure" when you could not confirm it.
Ten verified findings beat fifty guesses.

You can't write to this repository: give your findings as your answer. The maintainer
checks every finding against the code before anything changes.

## Second round

This snapshot follows the first round of reviews. The findings of that round are in
`review/inbox/`, and what was decided about each one, with the reason, is in
`review/DECISIONS.md`. The second commit of this repository holds the changes since then
(`git diff HEAD~1`, or "compare" on GitHub).

Most useful now, in this order:

1. **Check the fixes.** For each "Accepted" entry in `review/DECISIONS.md`, is the fix
   complete, or is there another way to the same hole? Main places: `crates/fileops/src/confined.rs`
   (protected folders and links), `fileops::is_other_computer`, `workbench/src/workspace/apply_edit.rs`,
   the `Acting` guard in `workbench/src/language_servers.rs`, `pages/src/windows.rs`
   (`read_inside`), `sandbox/src/windows/project.rs` (`walk`).
2. **Challenge the "Declined" entries** only with a concrete case that breaks.
3. **New findings** in code that changed.

Don't report again what `review/DECISIONS.md` already decides, unless you show the
decision is wrong.
