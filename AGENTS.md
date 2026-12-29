# Mycelium Runtime

`docs-agent/` is the specification. Read `crates.md`, `agents.md`, the rules in
`coherence.md`, and whatever covers your crate. "Agreed" was decided by the
operator and is not reopened. "Proposed" is the default: build on it, and send
the lead evidence if a test disproves it.

Each crate has one owner, and its own `AGENTS.md` saying what it owns, what it
refuses and which crates it may use.

## Working

- If the main checkout has an `AGENTS.local.md`, read it too. Git ignores it, and
  it holds the rules of the machine you work on. `git worktree list` names the
  main checkout first.
- Edit only your crate. Ask its owner for a change to another crate. The lead owns
  `runtime_protocol`, `acp_mock` and the workspace files, including the root
  `Cargo.toml`, `Cargo.lock` conflicts and `mise.toml`.
- Decide everything inside your crate yourself.
- Never set a `CARGO_TARGET_DIR` that another worktree uses, also not for
  `cargo check`: cargo then reports the other worktree's result as yours.
- Tests need no login, no network beyond this machine and no fixed port. Use
  `acp_mock` as the agent.
- Stop only processes you started, by their process ID.

## Simplicity

Each crate is as simple as its constraints allow. Before adding a type, a
setting, a trait or a dependency, check that something needs it today. A trait
with one implementation, an option nobody sets and a layer that only passes
calls on are all removed. Tests cover behaviour that could break unseen, not
every line.

## Deviations

`docs-agent/deviations.md` records where the build differs from the documents,
and problems that cost time. Send the lead a line for it when you:

- do something other than what a document says, with the reason
- find a library or harness behaving in a way nobody would expect
- leave a known limit in place

## Code

- Rust 2024, formatted by rustfmt, with `mise run lint` clean. Shared
  dependency versions go in the root `Cargo.toml`.
- Libraries return typed errors with `thiserror`. Only programs may use
  `anyhow`.
- No comment that explains how the code works: use names and small functions.
  Doc comments say what a public item guarantees.
- `unwrap` is a lint error outside tests. A test file starts with
  `#![allow(clippy::unwrap_used)]`.
- `let` the result, then check it. Leave a blank line after a closing brace.
- Every behaviour comes with a test, driven from outside the crate where
  possible. No sleeps: wait for the event, or control the clock.

## Commits

- `type(crate): [ai] title`, a short description, then a `Co-Authored-By`
  trailer for the model, then `Co-Authored-By: puppybat <puppybat@tb.pro>`.
  Merges have both too. Author and committer are
  `Claude <noreply@anthropic.com>`.
- Nothing that identifies the operator goes in: no names, accounts, emails,
  domains, home paths, machine names or employer. Read the whole diff and the
  message for these before each commit and push. Examples use atlas, orion,
  willow and example.com.
- Never print or commit a secret.
