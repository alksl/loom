# loom

loom is a knowledge vault shared by Neovim and Claude Code. One daemon, `loomd`, owns the vault
and a unix socket. Editors talk to it directly, and Claude sessions reach it through MCP.
Review notes on code are the first thing it holds. The design and the build order are in
[`.plans/2026-11-14-loom-v1.md`](.plans/2026-11-14-loom-v1.md).

- `loomd/` is the Rust crate with two binaries: the `loomd` daemon and the `loom` CLI.
  `loom mcp` (`loomd/src/mcp.rs`) is the stdio MCP server Claude spawns per session. Its tools
  `notes_list`, `note_get`, `note_reply`, `note_set_status` and `notes_refresh` forward to loomd,
  and each note added in the session's worktree arrives as a `notifications/claude/channel`
  notification.
  `loom note add|list|show|rm|refresh` and `loom reindex` are thin wrappers over loomd's methods,
  and `--json` prints a method's raw result. `loom note add lib/cart.rb:39-40 -m <body>` anchors a
  note to those lines, and `--rev` pins it to a commit. `loom note inspect <path>...` prints how
  loom parses a note file, as JSON, without loomd. `loomd/src/client.rs` is the socket client the
  CLI shares with `loom mcp`; one connection carries responses and events.
  Anchor refresh, which relocates a note's anchor against its worktree's git history, is in
  `loomd/src/anchor.rs`.
  `loomd/src/index.rs` is the SQLite index over the note files. It can be deleted at any time and
  is rebuilt from the files.
  `loomd` itself is in `loomd/src/daemon/`, and [`PROTOCOL.md`](PROTOCOL.md) documents its
  methods, events and error codes.
- `loom.nvim/` is the Neovim plugin. `require("loom")` offers `note_add(anchor, body)`,
  `list(filter)`, `open(id)` and `on(event, fn)`; each blocks and returns `result, err`, or takes a
  trailing `cb(err, result)`. It connects on first use to `vim.g.loom_socket`, `LOOM_SOCKET` or the
  default socket, follows every worktree's events, and reconnects when loomd comes back. `:Loom`
  lists the current worktree's notes, with `<CR>` to open a note file and `gd` to go to its anchor.
  `loom.nvim/test/run [spec]` builds loomd and runs the specs headless against it on a temp
  socket and vault.
- `claude/` is the Claude Code plugin: the MCP registration and the skills that use it.
- `systemd/` holds the user units that start `loomd` on the first connection.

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
