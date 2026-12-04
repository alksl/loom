# loomd

The Rust crate behind loom, with two binaries: the `loomd` daemon, which owns the vault and the
socket, and the `loom` CLI. [`PROTOCOL.md`](../PROTOCOL.md) specifies the files, loomd's methods,
its events and its error codes. `loom mcp`, the server a Claude session spawns, is described in
[`claude/README.md`](../claude/README.md).

## The CLI

The subcommands are thin wrappers over loomd's methods, and `--json` prints a method's raw result:

- `loom note add|list|show|rm|refresh`
- `loom task add|list|show|set|claim|release|done|reply|drop|request|research`
- `loom plan add|list|show|set|reply|expand|start|complete|archive|goal`
- `loom repo list`, one line per repo in `repos.toml`: its name, its main checkout, and its
  description or `(missing)` when the path is not there
- `loom reindex`

`loom note add lib/cart.rb:39-40 -m <body>` anchors a note to those lines, and `--rev` pins it to a
commit. `loom task list --ready` lists the tasks a claim would take now, and `loom task claim
--force` claims a task whose blockers are still open. `loom task upsert` reads one `task.upsert`
params object as JSON on stdin and prints the result as JSON, for source scripts. `loom plan goal
<slug>` prints a `/goal` command built from the plan's goal, which `claude -p "$(loom plan goal
<slug>)"` uses to start a worker, and fails when the plan has no goal.

These run without loomd:

- `loom note inspect <path>...`, `loom task inspect` and `loom plan inspect` print how loom parses
  a file, as JSON.
- `loom repo --json` prints the cwd's `{repo, worktree, main, branch}`: `repo` as `owner/name` and
  null without a remote, `branch` null when detached, and `main` true only in the repository's main
  worktree. Scripts can rely on that shape.
- `loom init` prints shell code; see [Paths and shell setup](#paths-and-shell-setup).

## Paths and shell setup

The vault is `~/.local/share/loom/`, and the socket is at `$XDG_RUNTIME_DIR/loom/loomd.sock`.
`loomd --socket`, `--vault` and `--db` (or `LOOM_SOCKET`, `LOOM_VAULT`, `LOOM_DB`) override them;
the index defaults to `index.db` in the vault.

To set those variables and `loom`'s completions in a shell, add this to its rc file, after
`compinit` in zsh:

```sh
eval "$(loom init)"            # zsh or bash; the shell comes from $SHELL, or name it: loom init zsh
loom init fish | source        # fish
```

A variable already set keeps its value. `loom init` writes no files and starts nothing.

## Install

`cargo install --path loomd` puts `loomd` and `loom` in `~/.cargo/bin`, which has to be on the
`PATH` Claude Code starts with, since the plugin runs `loom mcp` by name.
[`systemd/README.md`](../systemd/README.md) has the units that start loomd.

## Source map

| File in `loomd/src/` | Holds |
|---|---|
| `bin/` | the two binaries' entry points; `bin/loom.rs` is the CLI |
| `daemon/` | loomd itself: `tasks.rs` and `plans.rs` serve `task.*` and `plan.*` |
| `daemon/watch.rs` | announces files saved outside loomd |
| `daemon/repo.rs` | what loomd reads from git: a worktree's remote and branch, a repo's worktrees |
| `client.rs` | the CLI's and `loom mcp`'s socket client; responses and events share a connection |
| `mcp.rs` | `loom mcp` |
| `note.rs` | the note files |
| `anchor.rs` | anchor refresh, which relocates a note's anchor against its worktree's git history |
| `task.rs`, `plan.rs`, `categories.rs` | the v2 task and plan files and `categories.toml` |
| `repos.rs` | `repos.toml`, the repos loom knows |
| `index.rs` | the SQLite index over the vault's files; delete it at any time and it is rebuilt |
| `paths.rs` | the socket, vault and index paths, for every binary |

`task.rs`, `plan.rs` and `categories.rs` also hold the upsert's field-ownership rules and
`needs_triage`, as pure functions over a parsed file. Their `update` splices only the fields that
changed, sharing `note::write_changes` with its mtime retry.
