# loom.nvim

The Neovim plugin for loom: views of the vault's notes, tasks and plans, the keys to triage tasks,
and a Lua API over loomd's socket.

The plugin connects on first use to `vim.g.loom_socket`, `LOOM_SOCKET` or the default socket,
follows every worktree's events, and reconnects when loomd comes back. Its views redraw on events.

| Command | Shows | `<CR>` |
|---|---|---|
| `:Loom` | the current worktree's notes | opens the note file; `gd` goes to its anchor |
| `:Loom tasks` | the vault's open and doing tasks, by repo | opens [the task](#the-task-buffer) |
| `:Loom plans` | [the plans](#the-plan-list) that are not archived, by status | shows the plan |
| `:Loom plan <slug>` | [a plan's](#the-plan-view) progress, steps and decisions | opens a step |

## The task list

`:Loom tasks` groups tasks under a fold header per repo, with the count of its tasks, the most
urgent first and then the oldest. `<CR>` on a header toggles its fold. At 80 columns, with
`icons = false`:

```
acme/shop (3)
  open   doing  urgent                   review  #412  claude-01…  Apply the di…
  draft  open           asked  research  ci      #415              Fix the flak…
         open   low                      chore                     Move the pri…
no repo (1)
         open                            ?                         Tidy the dot…
```

A row is the [upstream state](#upstream-states) of its issue or pull request, the status, the
priority (blank for normal), and marks for a pending request and a research file; then the category,
the issue or pull request number and the session or person holding the claim; and last the title. An
open or doing task that needs triage has `?` before the category guessed for it, if any. Columns
line up down the whole list, a column no task fills takes no space, the claim is cut to 10 columns
and the title to fit the window as it was at the last redraw. All of it is text, so `/` finds a
title, a key, a session or, without icons, a state.

`dd` and `x` take a count or a visual range.

| Key | Does |
|---|---|
| `dd` | drop the task: status `dropped`, the file stays |
| `x` | mark it done |
| `u` | reopen the tasks the last `dd` or `x` closed; press again for the one before |
| `c` | set the category, picked with `vim.ui.select` from `categories.toml` |
| `p` | set the priority, picked with `vim.ui.select` |
| `gt` | open the task's worktree, or offer to create one |
| `gx` | open the task's URL |
| `r` | reply as `person`, in a small buffer that sends on `:w` |
| `R` | ask a session to research the task, with a one-line note or none; `<Esc>` asks nothing |
| `gn` / `ga` / `gr` | toggle: needs-triage only / done and dropped too / this repo only |
| `g?` | list the keys |

## Worktrees

`gt` goes through two functions given to setup:

```lua
require("loom").setup { worktree = { open = fn(path), create = fn(task, cb) } }
```

`open` defaults to a new tab with `:tcd` to the path. `create` has no default, and without it `gt`
on a task with no worktree only says so. With it, `gt` asks first, calls it, records the path it
passes to `cb` on the task, and opens it; a `cb()` with no path does neither.

## The task buffer

`<CR>` on a task opens it in `loom://task/<id>`, where the body is edited and `:w` saves only the
body, through `task.set`. At 60 columns, with `icons = false`:

```
Apply the discount before tax
acme/shop#412
doing · high · needs triage · github merged · asked
research
claim     claude-01M81Z30…@~/code/shop-412 · 2 hours ago
tags      review_requested
created   3 days ago, updated 2 hours ago
────────────────────────────────────────────────────────────
The discount is dropped when the cart is empty.

── Research ────────────────────────────────────────────────
It is dropped in `Cart#total`.

── Thread ──────────────────────────────────────────────────
claude · 1 day ago · reply
  I can take this.
person · 12 minutes ago · request, pending
  research this
```

The body runs from the rule under the header to the next section, if any, and the buffer never
writes the front matter. An edit that reaches outside the body is put back whole, with a notice,
and `:edit!` drops unsaved text.

The buffer redraws when its task changes; with unsaved text, the body is left as written and the
rest redraws. Undo does not reach past a redraw. Times and the width (the window's, 80 columns at
most) are fixed at the last redraw. "updated" is the task file's mtime.

The list's keys work here too; `g?` lists them by where they work.

- **Anywhere:** `gt` as in the list, `ge` opens the research file, and `gx` opens the URL under
  the cursor, or the task's when the cursor is on none.
- **Outside the body:** `dd`, `x`, `c`, `p`, `r` and `R` act on the task as in the list. In the
  body they edit as usual, with counts, registers and `.`.
- **Behind `<localleader>`, anywhere:** those six keys, `gt` and `gx`, so every action is
  reachable from the body too.
- **`R` on a visual selection of research lines:** comment on those lines, in a small buffer that
  sends on `:w`, for the session following the task's repo to answer. A selection in the body
  stays the built-in `R`, and one that leaves the research warns and sends nothing.

A pending comment shows under the last line it is on, in virtual lines that leave the research's
lines as they are, and those lines are highlighted with `LoomRequest`:

```
── Research ────────────────────────────────────────────────
It is dropped in `Cart#total`.
person · 2 minutes ago · comment, pending
  Which cart, the empty one?
```

When the research has changed under a comment so that its lines are gone or repeated, the comment
is listed under the Research rule instead, with the lines it was on quoted after `>`. The session
answers by editing the research and clearing the comment, and the comment disappears with it.

`u` stays undo everywhere; reopening a closed task is the list's.

## The plan list

`:Loom plans` groups the plans that are not archived under a fold header per status: in progress,
then proposed, then completed. At 80 columns, with `icons = false`:

```
in progress (2)
  cart  Fix the cart    [###-------]  1/4  acme/shop           1 doing · 1 ready
  ship  Ship the API    [##########]  3/3  acme/shop, acme/a…  completable
proposed (1)
  docs  Write the docs  [----------]  0/0
completed (1)
  tidy  Tidy the vault  [##########]  2/2
```

A row is the plan's status glyph (none without icons), its slug and title, a bar of its done steps
out of those not dropped, its repos, and how many steps are doing and ready to claim, or
`completable` once none is open or doing. The repos are cut first and then the title to fit the
window. The list redraws when a plan changes or a step is unblocked.

`<CR>` on a plan shows [its view](#the-plan-view), and on a header toggles its fold. `s` starts the
proposed plan under the cursor, and `g?` lists the keys.

## The plan view

`:Loom plan <slug>` shows a plan in `loom://plan/<slug>`, which is where to watch agents work it.
At 72 columns, with `icons = false`:

```
Fix the cart
in progress · revision 4 · acme/shop, acme/api
goal  Totals are right with discounts applied
[#####---------------]  1/4 done · 1 doing · 1 ready
<CR> step · gf file · r reply · ]] [[ jump · g? keys

── Overview ────────────────────────────────────────────────────────────
Discounts are applied after tax, so totals drift.

Fix the **contract** first, then the formats.

── Steps ───────────────────────────────────────────────────────────────
  done   Contract  acme/shop
  doing  Formats  acme/api  claude-…70R98Z
    open   Owned writes  acme/api  blocked by Docs
  open   Docs  acme/shop  ready

── Decisions ───────────────────────────────────────────────────────────
anton · 2 hours ago
  Docs go last.
```

The overview has markdown's highlights. A step names its repo only when the plan has several, and
the session holding its claim without the worktree, a ULID cut to its last six characters. `ready`
marks a step a claim would take now: open, unclaimed and not blocked, in a started plan. `blocked
by` names the step's open blockers by title. Decisions are the plan's replies.

The view redraws when one of its steps changes or is unblocked, or the plan changes, and each
window's cursor stays on the step it was on. Its help line lists only the keys that apply now.

| Key | Does |
|---|---|
| `<CR>` | open the step's [task buffer](#the-task-buffer) |
| `gf` | open the plan file |
| `s` | start a proposed plan |
| `C` | complete the plan, once no step is open or doing |
| `r` | reply as `$USER`, in a small buffer that sends on `:w` |
| `]]` / `[[` | go to the next or previous step; they take a count |
| `g?` | list the keys |

## Upstream states

A task from GitHub, or another source, carries the state of its pull request or issue there,
shown after the source in the task buffer and first in a row of the list. `open`, `draft`,
`merged` and `closed` each have a glyph and a `LoomUpstream*` group in GitHub's colour for that
state: green, grey, purple and red, in GitHub's dark or light shade to match `background`. A
colour you set on one of those groups yourself stays. A state loom.nvim does not know shows as its
word, unhighlighted.

## Icons and highlights

The task and plan views use Nerd Font glyphs, the same one for a field or state in each.

```lua
require("loom").setup { icons = false }             -- words, in the same layout
require("loom").setup { icons = { request = "?" } } -- replace single glyphs
```

[`lua/loom/icons.lua`](lua/loom/icons.lua) has the names and the default glyphs.
[`lua/loom/highlights.lua`](lua/loom/highlights.lua) has every `Loom*` highlight group, each a
default link that a colorscheme can set, apart from the upstream states' colours.

## Lua API

`require("loom")` offers `note_add(anchor, body)`, `list(filter)`, `open(id)`, `tasks(filter)`,
`task(id)`, `plans(filter)`, `plan(slug)` and `on(event, fn)`. Each blocks and returns
`result, err`, or takes a trailing `cb(err, result)`.

`require("loom.ui").task(id)` shows the task buffer, as `<CR>` in the list does, and
`require("loom.ui").plan(slug)` the plan view.

## Specs

`loom.nvim/test/run [spec]` builds loomd and runs the specs headless against it on a temp socket
and vault.
