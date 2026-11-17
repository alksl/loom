---
name: tasks
description: Use when working loom tasks or plans — claiming and finishing a task, triaging tasks that need a category, dispatching a plan's steps and following them, or archiving a finished plan into a doc. Also when a `<channel source="plugin:loom:loom" kind="task">` or `kind="plan"` tag arrives. Covers `tasks_list`, `task_claim`, `task_reply`, `task_done`, `task_set` for triage, `plan_add`, `plan_expand`, `tasks_follow`, `plan_complete`, `plan_archive`, and the two rules. Trigger on "loom task", "claim a task", "triage", "loom plan", "archive the plan", "tasks_follow".
---

# Working loom tasks and plans

A loom task is a unit of work in the vault that `loomd` owns. A plan is an overview plus a tree of
tasks, its steps. The `loom` MCP server's tools are the only way to touch either; never edit the
files under the vault. Your job is to claim an unclaimed task, do it, stage it, reply and mark it
done, or to triage, dispatch or archive when asked.

## The two rules

- **Never claim a task that is already claimed.** A `claimed_by` that is not yours means another
  session is on it. Don't call `task_claim` on it, and don't work it unclaimed. `task_claim` refuses
  a task someone else holds and names them; take that as final, not as something to retry or route
  around.
- **Stage, never commit.** `git add` the files that do the task and stop. The person reads
  `git diff --cached` and writes the commit.

## Claim, work, reply, done

1. Pick a task: `tasks_list` lists open and doing tasks, filtered by `category`, `plan`, `repo`,
   `worktree` and more. `task_get` gives the body and the replies so far; read the replies first,
   since a person may have answered an earlier question there.
2. Claim it with `task_claim`, unless `claimed_by` is set (rule one). A task in a plan is claimable
   only once the plan is `in_progress`; a `not in progress` error means wait for `plan_start`, not
   work around it. A task whose `blocked` is true waits on the tasks in `blocked_by`; loomd lets you
   claim it, but finish or ask about the blockers first.
3. Do the work in the task's worktree, following that repository's conventions for tests, and
   stage it (rule two).
4. Answer with `task_reply`: what you changed and that it is staged, or what you need. One or two
   sentences. The replies are where a plan's decisions are later read from, so name a decision and
   its reason when you make one.
5. `task_done` once the staged change does what the task asks. It clears your claim. If you stop
   without finishing, `task_release` hands it back as open, with a reply saying where it stands.
   Your claims are released when the session ends, and a crash leaves them held.

## Triage

A task **needs triage** when it has no category, a category the vault's `categories.toml` doesn't
define, or a model's guess below the threshold there. Source rules categorize first; you get what
they leave.

As the triager, call `tasks_follow {needs_triage: true}`. Each task that comes to need triage then
arrives as a tag with `kind="task" event="needs_triage"`. For a backlog,
`tasks_list {needs_triage: true}`.

For each, read `categories.toml` in the vault for the names, descriptions and examples, pick the
one category that fits, and set it with `task_set {id, category}`. That records the triage as
Claude's and locks the category against source upserts. If none fits, leave it and say why in a
`task_reply`; don't invent a name, since loomd rejects names the file doesn't define. Triage sets
the category and nothing else: don't claim, reprioritize or close what you triage.

A worker that takes one kind of task follows `tasks_follow {category: "<name>"}` and hears each
task added with that category or triaged into it later.

## Dispatching a plan

`plan_add {slug, title, body, repos, steps}` writes a proposed plan with its coarse top-level steps.
Deepen a step as the work reaches it with `plan_expand {slug, parent, steps}`. `plan_start` makes
the steps claimable; only start a plan the person has agreed to.

Follow it with `tasks_follow {plan: "<slug>"}`. Each change to a step then arrives as a tag with
`kind="task" event="changed"` and the step's `plan`, `status` and the fields that `changed`, with
the text naming who claimed it and what blocks it. You hear your own changes too. `plan_get` shows
the whole tree with status, claims and blockers when you need more than the push.

## Completing and archiving a plan

If you follow the plan, a tag with `kind="plan" event="completable"` arrives once no step is open
or doing; otherwise check `completable` in `plan_get`. Confirm with `plan_complete` only if the
person has agreed the plan is done, or asked you to close it.

`plan_archive {slug, body}` turns a completed plan into documentation, and `body` is that doc. Write
it from `plan_get`: the overview, then the decisions and their reasons, taken from the plan's
replies and its steps' replies (`task_get` on each step). Write it for a colleague about to work in
this area: what the system now does and why it is shaped that way, not the order the steps ran in.
loomd writes it to the plan's `doc` path, a file in a repo when the plan names one, otherwise
`docs/<slug>.md` in the vault. A doc written into
a repo is not staged; stage it there under rule two.

If a tool fails naming a socket, loomd isn't running. Say so and stop; the next call reconnects.
