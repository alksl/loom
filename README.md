# loom

loom is a knowledge vault shared by Neovim and Claude Code. One daemon, `loomd`, owns the vault
and a unix socket. Editors talk to it directly, and Claude sessions reach it through MCP.
Review notes on code are the first thing it holds. The design and the build order are in
[`.plans/2026-11-14-loom-v1.md`](.plans/2026-11-14-loom-v1.md).

- `loomd/` is the Rust crate with two binaries: the `loomd` daemon and the `loom` CLI. The CLI
  includes `loom mcp`, the stdio bridge Claude spawns.
  `loom note inspect <path>...` prints how loom parses a note file, as JSON.
  Anchor refresh, which relocates a note's anchor against its worktree's git history, is in
  `loomd/src/anchor.rs`.
  `loomd/src/index.rs` is the SQLite index over the note files. It can be deleted at any time and
  is rebuilt from the files.
  `loomd` itself is in `loomd/src/daemon/`, and [`PROTOCOL.md`](PROTOCOL.md) documents its
  methods, events and error codes.
- `loom.nvim/` is the Neovim plugin.
- `claude/` is the Claude Code plugin: the MCP registration and the skills that use it.
- `systemd/` holds the user units that start `loomd` on the first connection.

Notes live in `~/.local/share/loom/`, and the socket is at `$XDG_RUNTIME_DIR/loom/loomd.sock`.
`loomd --socket`, `--vault` and `--db` (or `LOOM_SOCKET`, `LOOM_VAULT`, `LOOM_DB`) override them;
the index defaults to `index.db` in the vault.
