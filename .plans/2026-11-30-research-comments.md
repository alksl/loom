# Comment on a task's research

## Context

Research on a task can be read in the task buffer but not answered: the only ways to react are a
task-wide reply (`r`) or a new request (`R`), and neither points at the passage in question. This
plan lets you select lines of the research in the task buffer, write a comment on them, and have
the session that follows the task's repo revise the research and clear the comment.

Decided: a comment anchors to selected lines, it is pushed to a session on save, and the
session answers by editing the research and clearing the comment, with no thread under it.

A comment is a new list in the task's frontmatter, beside `request`. Review notes cannot carry it,
because `note.add` resolves its worktree through git and rejects the vault
(`loomd/src/daemon/mod.rs:338`). The `request` slot cannot either: it holds one request, and a
second comment would replace the first.

Sessions get a new way to edit research in place. Today they can only append a section, and a
comment on one claim is answered by changing that claim.

Left out: a `loom task comment` CLI command, a mark in the task list, and commenting from the
research file opened with `ge`.

## Shape

A comment is `{id, by, at, body, start, end, snippet}`. As with a note's anchor, the snippet is
what counts and the 1-based line range into the research file is a hint.

- `task.comment {id, by, body, start, end, snippet}` appends a comment to the task `id`. loomd
  gives the comment its own id, made as a task's id is. It emits `task.changed` with
  `changed: ["comments"]`, then `task.commented` carrying the Task and the new `comment`. It
  refuses an empty body or snippet, and a task with no research file, with `-32602`.
- `task.comment_done {id, comment}` removes one comment and emits `task.changed` with
  `changed: ["comments"]`. An unknown comment id is `-32001`.
- `task.research_edit {id, old, new}` replaces the one occurrence of `old` in the research file.
  Zero or several occurrences are `-32602`. It emits `task.changed` with `changed: ["research"]`,
  which followers already hear.
- `task.get` returns each comment with `start` and `end` moved to where the snippet now is and a
  `state` of `ok` or `drifted`, computed on read and never written back. A snippet that is gone,
  or that now occurs more than once, is drifted.
- `task.list` takes `commented`, as it takes `requested`, so a session that starts later finds
  comments nobody heard.

## Phases

One commit each, test-first, on a branch `research-comments` in its own worktree. Before phase 1,
copy this plan to `.plans/2026-11-30-research-comments.md`. Each phase updates the docs it makes
untrue. Name each phase's tests with the prefix its Verification filter selects.

### 1. loomd stores and clears comments

- `loomd/src/task.rs`: `Comment`, and `comments: Vec<Comment>` on `Frontmatter` with
  `#[serde(default)]`. An upsert never touches it: extend the unit test
  `upsert_never_rewrites_body_priority_repo_worktree_claim_or_request`.
- `loomd/src/daemon/tasks.rs`: `comment` and `comment_done`, modelled on `request` (`:937`), which
  already writes the task and then emits its own event. `task_with_research_json` (`:226`) adds
  the relocated lines and `state`. `list` gains `commented` beside `requested` (`:685`).
- `loomd/src/anchor.rs`: `relocate` (`:135`) is pure text matching; make it `pub(crate)` and reuse
  it.
- `loomd/src/daemon/mod.rs`: dispatch the two methods beside `task.request` (`:302`).
- `PROTOCOL.md`: the field, both methods, the event, the list filter.
- Tests in `loomd/tests/tasks.rs`, beside `task_request_sets_a_request_and_task_set_clears_it`:
  a comment is stored and announced; two comments coexist; `comment_done` removes one; `task.get`
  moves a comment when a section is inserted above it and marks it drifted when its lines change.

### 2. loomd edits research in place

- `loomd/src/daemon/tasks.rs`: `research_edit`. The temp-file write and `seen_research` update at
  the end of `research` (`:988-992`) become a function both call.
- `loomd/src/daemon/mod.rs`, `PROTOCOL.md`.
- Tests in `loomd/tests/tasks.rs`: the one occurrence is replaced and announced; a missing and a
  repeated `old` are refused and leave the file alone.

### 3. Sessions hear a comment and answer it

- `loomd/src/mcp.rs`: `task_push` handles `task.commented` as it handles `task.requested`
  (`:349`), with a `commented_push` beside `requested_push` (`:480`). The content names who
  commented, the lines and the quoted snippet, then the body; the meta is
  `{kind: "task", event: "commented", id, repo, comment}`. New tools `task_research_edit` and
  `task_comment_done`, and `commented` on `tasks_list`.
- `claude/skills/tasks/SKILL.md` "Requests and research" and `claude/README.md`: on
  `event="commented"`, read the task, change the research with `task_research_edit`, then call
  `task_comment_done`.
- Tests in `loomd/tests/mcp.rs`, beside
  `mcp_tasks_follow_repo_pushes_a_request_on_one_of_its_tasks`: the push reaches a session
  following the repo; the two tools edit the research and clear the comment.

### 4. Neovim writes and shows comments

- `loom.nvim/lua/loom/actions.lua`: `M.comment(task, anchor)` opens the same kind of buffer as
  `M.reply` (`:47`) and sends `task.comment` with `by = "person"` on `:w`. The buffer set-up the
  two share becomes one function.
- `loom.nvim/lua/loom/task.lua`: `R` in visual mode over lines of the Research section calls it,
  as an `x`-mode mapping set in `create`. It stays out of `actions.keys`, whose keys the task list
  maps too, and the list shows no research. Normal-mode `R` still asks for research. A selection
  that leaves the research warns and sends nothing.
- `loom.nvim/lua/loom/task_render.lua`: `add_research` (`:101`) reports the row its text starts
  on. Each pending comment is drawn as virtual lines under its last quoted line, in `LoomRequest`,
  and its quoted lines are highlighted. Virtual lines keep buffer rows and research lines one to
  one, which the visual mapping depends on. Drifted comments are listed under the Research rule.
- `loom.nvim/README.md`: the key and what a pending comment looks like.
- Specs in `loom.nvim/test/task_spec.lua`: visual `R` sends the selected lines and their range; a
  comment renders under its lines; it disappears when `task.changed` reports it cleared.

## Verification

Per phase, only its own tests:

```sh
cargo test -p loomd --test tasks task_comment
cargo test -p loomd --test tasks task_research_edit
cargo test -p loomd --test mcp mcp_task_comment
loom.nvim/test/run task_spec
```

End to end, after `mise run install`: with a session following `anton/loom`, open a task
that has research with `:Loom tasks`, select two research lines, press `R`, write a comment and
`:w`. The comment appears under the lines, the session receives a `commented` push, and after it
answers, the research text has changed and the comment is gone from the buffer.

## Outside this repo

The global `loom-tasks` dispatcher skill tells a dispatcher what to do with `event="requested"`.
It needs the same for `event="commented"`. It does not live in this repository, so it is a
separate change after this branch merges, not part of any phase.
