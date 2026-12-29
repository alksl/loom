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
- `loom document append|edit|show|comment|comment-done`, on a task's id or a plan's slug and a
  document's name
- `loom repo list`, one line per repo in `repos.toml`: its name, its main checkout, and its
  description or `(missing)` when the path is not there
- `loom worktree [path]`, the tasks and plan steps that point at the worktree of a directory, the
  cwd by default; `--archived` adds the archived ones
- `loom labels [key=value]...`, the sessions holding all the labels given, or every one that holds
  any. It only lists, since a command's own connection ends with it
- `loom message send|list|show`, messages to sessions by their labels
- `loom reindex`

`loom note add lib/cart.rb:39-40 -m <body>` anchors a note to those lines, and `--rev` pins it to a
commit. `loom task list --ready` lists the tasks a claim would take now, and `loom task claim
--force` claims a task whose blockers are still open. `loom task upsert` reads one `task.upsert`
params object as JSON on stdin and prints the result as JSON, for source scripts. `loom plan goal
<slug>` prints a `/goal` command built from the plan's goal, which `claude -p "$(loom plan goal
<slug>)"` uses to start a session on it, and fails when the plan has no goal.

`loom message send colour=green --from <who> -m <body>` sends to the sessions holding those labels,
and reads the body from stdin without `-m`. `--from` is required and recorded as stated, since a
command holds no labels: it does not send as the session it runs in, even with `LOOM_LABELS` set.
Reading and answering a message take a session, so the CLI does neither.

Every `--repo` takes a repo's name or the path of a checkout. A relative path has to be `.` or `..`,
or start with `./` or `../`; anything else is read as a name.

`loom web` shows the vault in a browser. It opens on a board of what is waiting, ready, doing and
done, with a row for each proposed or started plan and one for tasks in no plan. A card opens its
task beside the board, and the open task and the repo and plan filters are part of the address, so a
view can be bookmarked. Pointing at a card, or reaching it with Tab, marks the tasks that block it
and the tasks it blocks. There is a list of all plans, and a page for each plan, with its steps as a
board or a graph, and each task.

`/graph` shows the same tasks as boxes with an arrow from each blocker to what waits for it, plan by
plan and from left to right in the order they can be done. An arrow whose blocker is done is
lighter, so the dark ones are what holds things up. A task that a filter leaves out is still drawn,
with a dotted border, when it blocks or waits for one that is shown. Tasks in no plan are drawn only
that way.

`/notes` shows the review notes, newest first, each with its file and lines, code, text and replies.
It shows the open ones unless you ask for the addressed ones or all, and filters by repo; a note
from a worktree without a remote goes under the worktree's path. The line numbers are those of the
last `note.refresh`, since the page never asks for one: refreshing writes to the notes.

Open pages follow the vault: a change made through loomd, or by saving one of its files, shows
within two seconds. The exception is a file saved so that it no longer parses, which loomd sends no
event for: the page then keeps the old text until something else changes. What you are doing stays
as it is, such as the scroll position, the open task and the focus. An update waits while you have a
list open, text selected or a mouse button down. When a page is not up to date for longer than a
moment, a line at the top says why and from when the page is, and goes away once it has caught up. A
tab that is hidden catches up when you come back to it.

It runs until you stop it and prints its address, `http://127.0.0.1:7717`; `--port` changes the
port, and `--port 0` lets the system choose one. Nothing can be changed from the pages, and the
server answers only requests to `127.0.0.1` or `localhost`. It can start before loomd does: a page
says when loomd cannot be reached, and loads once it can. It keeps a connection to loomd open, so
where systemd listens on loomd's socket, stopping only `loomd.service` starts loomd again.

These run without loomd:

- `loom note inspect <path>...`, `loom task inspect` and `loom plan inspect` print how loom parses
  a file, as JSON.
- `loom repo [path] --json` prints `{repo, worktree, main, branch}` for a directory, the cwd by
  default: `branch` is null when detached, and `main` true only in the repository's main worktree.
  `repo` is the repo's name, which loomd is asked for since `repos.toml` may give it one. Without an
  answer in 200 ms it is the name the remote gives, the last two parts of its URL, or null without a
  remote. Scripts can rely on that shape, but a name from `repos.toml` may have no slash. A
  directory called `list` is `./list`, since `loom repo list` is a command.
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
| `daemon/documents.rs` | the named documents of tasks and plans, and `document.*` |
| `daemon/follows.rs` | what label sets follow, and `follow.*` |
| `daemon/labels.rs` | which connection holds which labels, and `labels.*` |
| `daemon/messages.rs` | messages between sessions, and `message.*` |
| `daemon/watch.rs` | announces files saved outside loomd |
| `daemon/worktree.rs` | `worktree.get`, from a directory to its tasks and plan steps |
| `daemon/names.rs` | what a repo goes by, from `repos.toml` and the remotes of its checkouts |
| `daemon/repo.rs` | what loomd reads from git: a worktree's remote and branch, a repo's worktrees |
| `client.rs` | the CLI's and `loom mcp`'s socket client; responses and events share a connection |
| `follow.rs` | what a session follows, and what it is pushed for each event |
| `follow_set.rs` | the files of what label sets follow |
| `kept.rs` | the files of what label sets missed while no session held them |
| `mcp.rs` | `loom mcp` |
| `push.rs` | what `loom mcp` pushes to its session and when: merged, paced and tried again |
| `inbox.rs` | how a push gets there, the one place that knows the mechanism |
| `web.rs`, `web/` | `loom web`; its templates are in `loomd/templates/`, htmx in `loomd/assets/` |
| `note.rs` | the note files |
| `labels.rs` | a set of labels: its format, and how two sets compare |
| `anchor.rs` | anchor refresh, which relocates a note's anchor against its worktree's git history |
| `task.rs`, `plan.rs`, `categories.rs` | the v2 task and plan files and `categories.toml` |
| `message.rs` | the message files |
| `repos.rs` | `repos.toml`, the repos loom knows |
| `index.rs` | the SQLite index over the vault's files; delete it at any time and it is rebuilt |
| `paths.rs` | the socket, vault and index paths, for every binary |

`task.rs`, `plan.rs` and `categories.rs` also hold the upsert's field-ownership rules and
`needs_triage`, as pure functions over a parsed file. Their `update` splices only the fields that
changed, sharing `note::write_changes` with its mtime retry.
