---
name: todo
description: Use when the user asks to note something for later as a loom task — "add a todo", "make that a task", "loom todo", "put it on the list", "track this in loom" — or invokes `loom:todo`. Covers adding one task from the conversation with `task_add`, passing the session's `worktree` so loomd fills in the repo, when to attach it to a plan, and what to do when the plan cannot take it. To work or triage existing tasks, see `loom:tasks`.
---

# Adding a loom task from the conversation

`loom:todo` turns one thing from the conversation into one loom task with `task_add`, so a
session or person can pick it up later. It adds the task and stops: it doesn't claim, start or
work it.

## Write it for someone who wasn't here

The reader has none of this conversation. Give the task:

- a `title` that names the work as an action, specific enough to tell apart in `tasks_list`;
- a `body` in markdown with what to do, why, and where: file paths, symbols, commands, the error
  text, and what was already ruled out. Say what done looks like when it isn't obvious.

Set `priority`, `category` or `tags` only when the user gave them.

## Where it belongs

`loom mcp` fills nothing in from the session, so pass this session's worktree yourself:
`worktree` takes any directory in it, such as the cwd. loomd derives `repo` from the worktree, so
leave `repo` out. Pass a different `worktree` or `repo` only when the user says the task belongs
elsewhere.

Attach it to a plan only when one is clearly in play: you are following a plan, you were briefed
with one, or the user names one. Then pass `plan` with its slug, and `parent` with the step's id
when the task is a sub-step of one; `plan_get` gives the ids. Otherwise add it on its own; don't
guess a plan from the topic.

If `task_add` fails because the plan doesn't exist or is archived, the task was not added. Tell
the user, and add it on its own or to another plan only once they say which.

## One task, confirmed

One todo makes one task. If the user listed several things, ask whether they want one task each
before adding more than one. Then confirm back with the task's `id` and title, and the plan it
went into, if any.
