---
name: plan
description: Use when a plan should live in loom rather than in one session — "plan this", "make a plan", "long-term plan", "cross-repo" work, "resume the plan", "loom plan", or any plan mode, where the loom plan is the deliverable. Covers scouting repos with `repos_list`, drafting with `plan_add` and `blocked_by`, revising with `revision` so a concurrent edit fails instead of being overwritten, recording decisions with `plan_reply`, and resuming. To work a plan's steps, see `loom:tasks`.
---

# Planning in loom

Write the plan in loom in plan mode, and whenever a plan should outlive this session, spans repos,
or will be worked by more than one agent. In plan mode the file under `~/.claude/plans` is scratch
for your own thinking; what the person approves is the loom plan, so name its slug when you present
it.

## Scout

`repos_list` gives each repo loom knows with its main checkout `path` and its `worktrees`. Read a
repo's code before writing its steps. Skip a repo marked `missing` or with an `error`. Use the
`name`s it returns.

## Draft

1. `plan_add {slug, title, body, repos, steps}` writes the plan as `proposed`. `body` is the
   overview: why the plan exists and how the steps fit together. Give each step a `title`, a `body`
   someone without this conversation can work from, its `repo`, and its `worktree` when you know
   it. Steps without a `repo` take the plan's when `repos` names exactly one. Set `goal` to one
   sentence that says when the plan is met: sessions working its steps keep going until it is.
2. A step can name existing tasks in `blocked_by`. For blockers among the steps you are adding,
   take their ids from the `tree` that comes back and `task_set {id, blocked_by}`.
3. `plan_expand {slug, parent, steps, revision}` adds children to a step as the work reaches it;
   there is no need to detail every step up front.
4. `plan_start {slug}` only once the person agrees to the plan.
5. Start a session on it with the plan's goal as its `/goal`:
   `claude -p "$(loom plan goal <slug>)"`.

## Revise

- Pass the `revision` from your last `plan_get` to `plan_set` and `plan_expand`. If another session
  revised the plan since, the call changes nothing and fails with `-32015`. Re-read with
  `plan_get`, merge their change into yours, and retry with the new revision. Never retry without
  `revision` to push yours through: that silently overwrites their work.
- Drop a step with `task_set {id, status: "dropped"}` and move one with `task_set {id, parent}`.
  `task_set` takes no `revision`, so re-read the plan with `plan_get` just before.
- Record each decision and its reason with `plan_reply`. Text too long for the overview or a reply,
  such as a design or research, goes in a document of the plan; see Documents in `loom:tasks`.
  Writing one leaves `revision` alone.

## Resume

A session's start-up instructions list the proposed and in-progress plans that name its repo;
otherwise `plans_list {repo}` lists them. Then `plan_get {slug}`, and read the replies before
acting.
