# loom

loom is a vault of review notes, tasks, plans and messages shared by Neovim and Claude Code. One
daemon, `loomd`, owns the vault and a unix socket. Neovim and the `loom` CLI talk to the socket
directly, and each Claude session reaches it through `loom mcp`, an MCP server the session spawns.

A note is a review comment anchored to lines of code in a worktree. A task is something to do,
which a session claims and works; a plan is a tree of tasks. A message goes from one session to
others by the labels they hold, and is kept until they have read it. [`PROTOCOL.md`](PROTOCOL.md)
specifies the files, loomd's methods, its events and its error codes.

## Layout

Each part has its own README with the details.

- [`loomd/`](loomd/README.md) is the Rust crate with two binaries, the `loomd` daemon and the
  `loom` CLI. Its README covers the CLI, the paths and environment variables, and a map of the
  source.
- [`loom.nvim/`](loom.nvim/README.md) is the Neovim plugin: `:Loom` for a worktree's notes,
  `:Loom tasks` to triage tasks, `:Loom plans` and `:Loom plan <slug>`, and a Lua API.
- [`claude/`](claude/README.md) is the Claude Code plugin. Its README covers the MCP tools a
  session gets, what is pushed to it, the Stop hook that keeps a plan's goal, and the skills.
- [`systemd/`](systemd/README.md) holds the user units that start `loomd` on the first connection.
- [`sources/`](sources/github/README.md) holds example scripts that feed tasks into loom;
  `sources/github/` turns GitHub notifications into tasks.

The vault is `~/.local/share/loom/`, and the socket is at `$XDG_RUNTIME_DIR/loom/loomd.sock`.

## Interface

Every way in ends at loomd's socket and reaches the same methods, so a note added from a shell
shows up in Neovim and in a Claude session.

- **Neovim:** `:Loom`, `:Loom tasks`, `:Loom plans` and `:Loom plan <slug>`, with keys to triage
  tasks. See [`loom.nvim/`](loom.nvim/README.md).
- **Lua:** `require("loom")`, with `note_add`, `list`, `tasks`, `plans` and `on`. See the
  [Lua API](loom.nvim/README.md#lua-api).
- **A shell or script:** `loom note`, `loom task`, `loom plan` and `loom message`, with `--json` for
  a method's raw result. See [the CLI](loomd/README.md#the-cli).
- **A browser:** `loom web`, read-only pages on this machine. See
  [the CLI](loomd/README.md#the-cli).
- **A Claude session:** MCP tools such as `notes_list`, `task_claim` and `plan_get`, and notes,
  tasks and messages pushed to the session. See [`claude/`](claude/README.md).
- **Your own client:** JSON-RPC lines on the socket, with the methods `note.*`, `task.*`, `plan.*`
  and `message.*` and loomd's events. See [`PROTOCOL.md`](PROTOCOL.md).

The vault's files are an interface too: they are markdown with YAML frontmatter, and loomd
announces a file saved outside it, such as one edited in Neovim.

## Install

`mise run install` installs every part from this checkout, is safe to rerun, and adds the
[GitHub source](sources/github/README.md) when `sources/github/github.env` exists. It runs
`scripts/install`, which also works without mise. To install a part by hand, follow its README.

[Stopping loomd](systemd/README.md#stopping-loomd) means stopping its socket unit too, since any
open session reconnects and so starts it again.

## Checking it end to end

1. Install as above. The socket is listening, and the first `loom` command starts `loomd.service`:

   ```sh
   systemctl --user status loomd.socket
   loom note list
   ```

2. In one worktree, start a session with the channel on, and accept the development-channels
   dialog. The startup notice names `plugin:loom@loom`, and `/mcp` lists `plugin:loom:loom` as
   connected.

   ```sh
   claude --dangerously-load-development-channels plugin:loom@loom
   ```

3. In a different worktree, start a plain session:

   ```sh
   claude
   ```

4. In nvim in the first worktree, add a note on two lines of the current file:

   ```vim
   :!loom note add %:39-40 -m "This drops the discount when the cart is empty"
   ```

5. The first session shows the note arrive, and the second shows nothing.
6. Ask the first session to address it. The reply appears under the note in `:Loom`, the fix is in
   `git diff --cached`, and nothing was committed.
