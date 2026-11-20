# loom.nvim

The Neovim plugin for loom: views of the vault's notes, tasks and plans, the keys to triage tasks,
and a Lua API over loomd's socket.

The plugin connects on first use to `vim.g.loom_socket`, `LOOM_SOCKET` or the default socket,
follows every worktree's events, and reconnects when loomd comes back. Its views redraw on events.

| Command | Shows | `<CR>` |
|---|---|---|
| `:Loom` | the current worktree's notes | opens the note file; `gd` goes to its anchor |
| `:Loom tasks` | the vault's open and doing tasks, by repo | opens the task file |
| `:Loom plans` | the plans that are not archived | shows the plan, as `:Loom plan` does |
| `:Loom plan <slug>` | a plan's progress and task tree | opens the file under the cursor |

## Triage in `:Loom tasks`

Tasks sit under a fold header per repo, the most urgent first and then the oldest, and `<CR>` on a
header toggles its fold. A row starts with `!` for urgent, `+` for high or `-` for low priority,
and has `?` for the category of an open or doing task that needs triage.

`dd` and `x` take a count or a visual range.

| Key | Does |
|---|---|
| `dd` | drop the task: status `dropped`, the file stays |
| `x` | mark it done |
| `u` | reopen the tasks the last `dd` or `x` closed; press again for the one before |
| `p` | set the priority, picked with `vim.ui.select` |
| `gt` | open the task's worktree, or offer to create one |
| `gx` | open the task's URL |
| `r` | reply as `person`, in a small buffer that sends on `:w` |
| `gn` / `ga` / `gr` | toggle: needs-triage only / done and dropped too / this repo only |
| `g?` | list the keys |

`gt` goes through two functions given to setup:

```lua
require("loom").setup { worktree = { open = fn(path), create = fn(task, cb) } }
```

`open` defaults to a new tab with `:tcd` to the path. `create` has no default, and without it `gt`
on a task with no worktree only says so. With it, `gt` asks first, calls it, records the path it
passes to `cb` on the task, and opens it; a `cb()` with no path does neither.

## Lua API

`require("loom")` offers `note_add(anchor, body)`, `list(filter)`, `open(id)`, `tasks(filter)`,
`plans(filter)`, `plan(slug)` and `on(event, fn)`. Each blocks and returns `result, err`, or takes
a trailing `cb(err, result)`.

## Specs

`loom.nvim/test/run [spec]` builds loomd and runs the specs headless against it on a temp socket
and vault.
