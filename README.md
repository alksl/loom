# loom

loom is a knowledge vault shared by Neovim and Claude Code. One daemon, `loomd`, owns the vault
and a unix socket. Editors talk to it directly, and Claude sessions reach it through MCP.
It holds review notes on code, and tasks and plans for agents to claim and work. The newest plan is
[`.plans/2026-11-15-loom-tasks.md`](.plans/2026-11-15-loom-tasks.md); tasks and plans are specified
in [`PROTOCOL.md`](PROTOCOL.md). The CLI and `loom mcp` reach them, and so does nvim, through
`:Loom tasks`, `:Loom plans` and `:Loom plan <slug>`.

- `loomd/` is the Rust crate with two binaries: the `loomd` daemon and the `loom` CLI.
  `loom mcp` (`loomd/src/mcp.rs`) is the stdio MCP server Claude spawns per session. Its tools
  `notes_list`, `note_get`, `note_reply`, `note_set_status` and `notes_refresh` forward to loomd;
  `notes_list {all: true}` lists every worktree's notes. Each note added in the session's worktree
  arrives as a `notifications/claude/channel` notification, and so does each note added in a
  worktree the session follows with `notes_follow`, until `notes_unfollow`. The followed set lives
  in the `loom mcp` process and ends with the session.
  The task tools `tasks_list`, `task_get`, `task_add`, `task_set`, `task_claim`, `task_release`,
  `task_done` and `task_reply`, and the plan tools `plans_list`, `plan_get`, `plan_add`,
  `plan_expand`, `plan_start`, `plan_complete` and `plan_archive`, forward to loomd the same way. A
  session claims as `claude-<ULID>@<its worktree>` and releases its claims when stdin closes or it
  gets SIGINT or SIGTERM. The server's instructions tell the session that id, its repo as
  `owner/name` or that it has none, its worktree, and whether that is the main worktree, read once
  at start. `tasks_list {claimed: false}` lists only unclaimed tasks. `task_claim` on an unclaimed
  task whose worktree, or with none its repo, is not the session's claims nothing and says where
  the task belongs, until called again with `confirmed: true`; loomd itself refuses no claim.
  `tasks_follow {category | needs_triage | plan | repo}` adds a task stream to the followed set,
  until `tasks_unfollow`: tasks added or triaged into a category, tasks that need triage, each
  change to a plan's steps and the plan becoming completable, or a repo's new tasks and changes to
  their status, claim, worktree or category (`repo: true` is the session's own; matched ignoring
  case). An event matching several followed streams is pushed once.
  `loom note add|list|show|rm|refresh`, `loom task add|list|show|set|claim|release|done|reply`,
  `loom plan add|list|show|set|expand|start|complete|archive` and `loom reindex` are thin wrappers
  over loomd's methods, and `--json` prints a method's raw result. `loom task upsert` reads one
  `task.upsert` params object as JSON on stdin and prints the result as JSON, for source scripts.
  `loom note add lib/cart.rb:39-40 -m <body>` anchors a note to those lines, and `--rev` pins it to
  a commit. `loom note inspect <path>...` prints how loom parses a note file, as JSON, without
  loomd. `loom repo --json` prints the cwd's `{repo, worktree, main, branch}` without loomd, with
  `repo` as `owner/name` and null without a remote, `branch` null when detached, and `main` true
  only in the repository's main worktree; scripts can rely on that shape.
  `loomd/src/client.rs` is the socket client the CLI shares with `loom mcp`; one connection
  carries responses and events.
  Anchor refresh, which relocates a note's anchor against its worktree's git history, is in
  `loomd/src/anchor.rs`.
  `loomd/src/task.rs`, `plan.rs` and `categories.rs` parse and write the v2 task and plan files
  and `categories.toml`. They hold the upsert's field-ownership rules and `needs_triage` as pure
  functions over a parsed file, and `update` splices only the fields that changed, sharing
  `note::write_changes` with its mtime retry. `loom task inspect` and `loom plan inspect` print a
  parse as JSON, like `loom note inspect`.
  `loomd/src/index.rs` is the SQLite index over the note, task and plan files. It can be deleted
  at any time and is rebuilt from the files.
  `loomd` itself is in `loomd/src/daemon/`: `tasks.rs` and `plans.rs` serve `task.*` and `plan.*`,
  and `watch.rs` announces files saved outside loomd. [`PROTOCOL.md`](PROTOCOL.md) documents its
  methods, events and error codes.
- `loom.nvim/` is the Neovim plugin. `require("loom")` offers `note_add(anchor, body)`,
  `list(filter)`, `open(id)`, `tasks(filter)`, `plans(filter)`, `plan(slug)` and `on(event, fn)`;
  each blocks and returns `result, err`, or takes a trailing `cb(err, result)`. It connects on first
  use to `vim.g.loom_socket`, `LOOM_SOCKET` or the default socket, follows every worktree's events,
  and reconnects when loomd comes back. `:Loom` lists the current worktree's notes, with `<CR>` to
  open a note file and `gd` to go to its anchor. `:Loom tasks` lists the vault's open and doing
  tasks, and `:Loom plan <slug>` shows a plan's progress and task tree; in both, `<CR>` opens the
  file under the cursor. `:Loom plans` lists the plans that are not archived, with `<CR>` to show
  one as `:Loom plan` does. The views are read-only and redraw on events; a task changes by
  editing its file.
  `loom.nvim/test/run [spec]` builds loomd and runs the specs headless against it on a temp
  socket and vault.
- `claude/` is the Claude Code plugin. `.mcp.json` runs `loom mcp` as the server `loom`. The
  `review-notes` skill teaches Claude the note tools and their three rules. The `tasks` skill is
  the contract a session keeps while it works a task or plan. It leaves which session picks up
  what, and whether a session commits, to the machine's own config. The `todo` skill, invoked as
  `loom:todo`, adds one task from the conversation in the session's worktree, attached to a plan
  only when one is clearly in play.
  `.claude-plugin/marketplace.json` at the repo root lists the plugin, so the repo is its own
  marketplace.
- `systemd/` holds the user units that start `loomd` on the first connection. `loomd.socket`
  listens on the default socket and hands loomd the descriptor, and `loomd.service` runs
  `~/.cargo/bin/loomd`.
- `sources/` holds example scripts that feed tasks into loom.
  [`sources/github/`](sources/github/README.md) turns GitHub notifications into tasks.

Notes live in `~/.local/share/loom/`, and the socket is at `$XDG_RUNTIME_DIR/loom/loomd.sock`.
`loomd --socket`, `--vault` and `--db` (or `LOOM_SOCKET`, `LOOM_VAULT`, `LOOM_DB`) override them;
the index defaults to `index.db` in the vault. `loomd/src/paths.rs` resolves them for every binary.

To set those variables and `loom`'s completions in a shell, add this to its rc file, after
`compinit` in zsh:

```sh
eval "$(loom init)"            # zsh or bash; the shell comes from $SHELL, or name it: loom init zsh
loom init fish | source        # fish
```

A variable already set keeps its value. `loom init` writes no files and starts nothing.

## Install

`mise run install` installs everything below from this checkout, is safe to rerun, and adds the
[GitHub source](sources/github/README.md) when `sources/github/github.env` exists. It runs
`scripts/install`, which also works without mise.

By hand, `cargo install --path loomd` puts `loomd` and `loom` in `~/.cargo/bin`, which has to be
on the `PATH` Claude Code starts with, since the plugin runs `loom mcp` by name.

The units start loomd on the first connection to the socket:

```sh
mkdir -p ~/.config/systemd/user
cp systemd/loomd.socket systemd/loomd.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now loomd.socket
```

`loomd.service` runs `~/.cargo/bin/loomd`; change `ExecStart` if the binary lives elsewhere. It
gets the user manager's environment, not the shell's, so a `LOOM_VAULT` or `LOOM_DB` from
`loom init` doesn't reach it. Set them with `systemctl --user edit loomd.service`, as
`Environment=` lines under `[Service]`. A shell whose `LOOM_SOCKET` points anywhere but the default
socket bypasses the unit.

The plugin installs from the repo as a local marketplace. Claude Code loads it in place from
`claude/`, so edits apply at the next session start without reinstalling:

```sh
claude plugin marketplace add /path/to/loom
claude plugin install loom@loom
```

Channels are a research preview, so the push of new notes needs the development flag on every
session that should receive them. Without it the tools still work and only the push is lost:

```sh
claude --dangerously-load-development-channels plugin:loom@loom
```

`server:loom` does not match, because Claude Code names a plugin's server `plugin:loom:loom`, and
the note arrives as `<channel source="plugin:loom:loom" …>`. `claude --plugin-dir claude` loads the
plugin for one session without installing it, as `loom@inline`; whether the channel flag accepts
`plugin:loom@inline` is undocumented and untried. The plugin docs on the marketplace, `--plugin-dir`
and the channel flag are at https://code.claude.com/docs/en/plugins/create and
https://code.claude.com/docs/en/channels-reference.

## Checking it end to end

1. Install as above. `systemctl --user status loomd.socket` shows it listening, and the first
   `loom note list` starts `loomd.service`.
2. In one worktree, start `claude --dangerously-load-development-channels plugin:loom@loom` and
   accept the development-channels dialog. The startup notice names `plugin:loom@loom`, and `/mcp`
   lists `plugin:loom:loom` as connected.
3. In a different worktree, start a plain `claude`.
4. In nvim in the first worktree, add a note on two lines, for example
   `:!loom note add %:39-40 -m "This drops the discount when the cart is empty"`.
5. The first session shows the note arrive, and the second shows nothing.
6. Ask the first session to address it. The reply appears under the note in `:Loom`, the fix is in
   `git diff --cached`, and nothing was committed.
