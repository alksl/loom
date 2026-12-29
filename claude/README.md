# The Claude Code plugin

`.mcp.json` runs `loom mcp` as the server `loom`, `hooks/hooks.json` holds its Stop hook, and
`skills/` holds the plugin's six skills.
`.claude-plugin/marketplace.json` at the repo root lists the plugin, so the repo is its own
marketplace.

## Install

The plugin installs from the repo as a local marketplace. Claude Code loads it in place from
`claude/`, so edits apply at the next session start without reinstalling:

```sh
claude plugin marketplace add /path/to/loom
claude plugin install loom@loom
```

`claude --plugin-dir claude` loads the plugin for one session without installing it. The plugin docs
on the marketplace and `--plugin-dir` are at https://code.claude.com/docs/en/plugins/create.

## What a session gets

`loom mcp` (`loomd/src/mcp.rs`) is the stdio MCP server Claude spawns per session. Its tools
forward to loomd:

- Notes: `notes_list`, `note_get`, `note_reply`, `note_set_status`, `notes_refresh`.
- Tasks: `tasks_list`, `task_get`, `task_add`, `task_set`, `task_claim`, `task_release`,
  `task_done`, `task_reply`, `task_research`, `task_research_edit`, `task_request_done`,
  `task_comment_done`.
- Plans: `plans_list`, `plan_get`, `plan_add`, `plan_set`, `plan_reply`, `plan_expand`,
  `plan_start`, `plan_complete`, `plan_archive`, and `plan_goal_check` for the Stop hook.
- Documents of tasks and plans: `document_append`, `document_edit`, `document_get`,
  `document_comment`, `document_comment_done`.
- Waiting: `tasks_wait {plan?, timeout_s?}` returns as soon as a step of an in-progress plan is
  ready for the session's repo, or `[]` after `timeout_s` (300 s, at most 600). It re-checks on the
  bridge's loomd events rather than polling, so a headless session, which no push can wake, can
  wait for another session's step.
- Repos: `repos_list`, the repos in the vault's `repos.toml` with their main checkouts and
  worktrees, so a session drafting a plan across repos can find and read their code.
- Worktrees: `worktree_get {worktree?, archived?}`, the tasks and plan steps that point at the
  worktree of a directory, each step with its plan's slug, title and status.
- Labels: `labels_take {labels, exclusive?}`, `labels_release`, `labels_list {labels?}`.
- Messages: `message_send {to, body, refs?, expects_answer?}`, `message_reply {id, body, refs?,
  expects_answer?}`, `messages_read {ids}`, `messages_list {unread?, unanswered?, held?}`,
  `message_get {id}`.

## Identity

A session claims as `claude-<ULID>@<its worktree>` and releases its claims when stdin
closes or it gets SIGINT or SIGTERM. The server's instructions tell the session that id, its repo
by name or that it has none, its worktree, and whether that is the main worktree, read once
at start. They also list the proposed and in-progress plans that name the session's repo, at most
10, each with its slug, status, steps finished out of total and its title quoted as text to read,
and they name the repos in `repos.toml`. A line counts the unread messages waiting for the session's
labels. Each part is left out when it would be empty, and all of them when loomd doesn't answer
within half a second.

What the repo goes by is [loomd's to say](../PROTOCOL.md#repostoml). The bridge asks again whenever
a tool needs it, so only the name in the instructions can be out of date, and the tools take that
one too. While loomd doesn't answer, the name is the one the repo's remote gives.

## Labels

A session can hold a set of [labels](../PROTOCOL.md#labels) it is addressed by. Whoever starts it
asks for them in `LOOM_LABELS`, as `key=value` separated by whitespace and without quoting. The bare
word `exclusive` among them asks that no other session hold the identical set:

```sh
LOOM_LABELS='colour=green fruit=pear exclusive' claude
```

`loom mcp` takes the labels when it connects, before the session's first turn, and again after every
reconnect. When another session is in the way it goes on trying for 5 seconds, since that may be
this session's old process, still ending. After that the session holds no labels, and nothing more
is tried until the next reconnect or `labels_take`. It is told so once, with who holds them, and
told again if a later reconnect gets them back. A value that is not a set of labels, and a loomd too
old to know them, are told the same way. Everything else works without labels.

`labels_take` answers at once, without the 5 seconds. What it or `labels_release` last asked for is
what later reconnects take, in place of the variable. When the client cancels either call, the
session is told once what the call did to its labels, as it is of a refusal.

`loom labels` shows who holds which.

## Claims

`tasks_list {claimed: false}` lists only unclaimed tasks, and `tasks_list {ready: true}` only the
ones a claim would take now: open, unclaimed, unblocked, and in no plan or a started one.
`task_claim` on an unclaimed task whose worktree, or with none its repo, is not the session's
claims nothing and says where the task belongs, until called again with `confirmed: true`. loomd
refuses a claim on a blocked task, naming its open blockers; `force: true` overrides that, and the
tool tells Claude to pass it only when the user asks.

## Pushed notes

Each note added in the session's worktree is pushed to it. So is each note added in a worktree the
session follows with `notes_follow`, until `notes_unfollow`. Following a plan with
`tasks_follow {plan}` does the same for the worktrees its open and doing steps point at, until
`tasks_unfollow {plan}`. A claim's `revisions` stream brings no notes. `notes_list {all: true}`
lists every worktree's notes.

A note arrives once however many of these reach it, and names every matching step in `step` and its
plan in `plan`, comma-separated, a note in the session's own worktree included. The steps are those
there when the note was added, so ones added, moved or finished after the follow are taken into
account.

## Pushed tasks

`tasks_follow` adds one task stream to the followed set, until `tasks_unfollow`:

- `category`: tasks added or triaged into that category.
- `needs_triage`: tasks that need triage.
- `plan`: each change to the plan's steps or documents, comments on those documents, a step becoming
  unblocked, each new revision of the plan with the steps it added, the plan becoming completable,
  and the [notes](#pushed-notes) of its steps' worktrees.
- `repo`: the repo's new tasks, requests on its tasks and comments on their documents, changes to
  their status, claim, worktree, category or documents, and a task becoming unblocked. `repo: true`
  is the session's own, a checkout's absolute path is that checkout's, and a name is any that the
  repo [is found by](../PROTOCOL.md#repostoml), ignoring case.

A successful `task_claim` on a step of a plan makes the session follow that plan's revisions and
the unblocks of its unclaimed steps for the rest of the session; `tasks_follow` lists it as
`{revisions: "<slug>"}`. A revision the session made itself is not pushed back to it.
`plan_set` and `plan_expand` take the `revision` the session read, and fail naming the current one
when the plan has moved on since.

An event matching several followed streams is pushed once. `tasks_follow` and `notes_follow` cover
what happens after them, and fail, following nothing, when loomd cannot be reached.

## Stored follows

loomd [stores](../PROTOCOL.md#follows) what a session with [labels](#labels) follows for its label
set. Every session holding the identical set shares those follows, so one's unfollow is for all of
them, and a later session that takes the set has them from the start. It is told once what they are,
on its next push or tool result.

While no session holds the set, loomd keeps the newest 200 changes one would have been pushed, the
notes of the worktrees its last sessions ran in included. The first session to take the set gets
them after its unread messages, each as a line of about 300 characters with the attributes it would
have had and `at`, the time it happened. The first of those pushes says how many there are and how
many older ones were dropped.

The follows of a session without labels, or refused them, live in its `loom mcp` process and end
with it, as do those made before labels were taken and the `revisions` stream of a claim. Nothing is
kept for them. A follow's result says whether it was stored.

A set nobody has held for 30 days loses its follows and what it missed.

## Pushed messages

A [message](../PROTOCOL.md#messages) sent to labels the session holds is pushed whole, under lines
saying who sent it, as loomd recorded it, and what it is about. A sender that only stated its name,
as the CLI does, is marked so. A session without labels is pushed none.

loomd sends every unread message again each time the session takes its labels. The bridge remembers
which it has pushed for which label set, and drops those for as long as its process lives. So a
reconnect repeats nothing, and a restarted session gets what is still unread. A push that Claude
Code drops is not repeated by the same process; `messages_list {unread: true}` finds the message.

The bridge tells loomd when the session's inbox took a push, which is what a message's `pushed`
records. It does not mean that the session has seen it.

## How a push is delivered

`loom mcp` posts each push to its own session's
[inbox](https://code.claude.com/docs/en/cross-session-messaging#the-sessions-inbox-socket), the
socket Claude Code names in `CLAUDE_CODE_MESSAGING_SOCKET`. That wakes an idle session. The line a
message has to be is undocumented, so an update of Claude Code can break it. A session that bypasses
permissions gets loom's pushes without the approval Claude Code asks for on messages from outside,
since `loom mcp` is its own child.

A push counts as taken once Claude Code has closed the connection, which is within 5 seconds.
Otherwise the same push is posted again, after 100 ms and then at growing intervals, of up to 5
seconds while the inbox cannot be reached and up to 60 when it was reached but did not answer. Later
pushes wait behind it. A session can be told something twice that way.

After 30 seconds of that, the session's next tool result says once that pushes do not reach it and
which tools to call instead, and the next push posted after it says that they do again. A session
without an inbox, as with an older Claude Code or in its bare mode, is told the same at its first
tool result. Its pushes are dropped, and loomd keeps its messages as unpushed.

## Merged pushes

Notes, tasks and messages alike wait 250 ms for others to join them, and after a push the next goes
no sooner than two seconds later, so a burst costs the session one turn. After 20 pushes in a row
each waits for the next of an allowance that regains one every 30 seconds, and what comes meanwhile
merges into it.

Claude Code keeps at most 50 messages a session has not read and drops the rest, as it would while
the session sits at a permission prompt overnight. So once 40 pushes are out and no turn has ended,
the rest wait and merge until one does. The Stop hook's call of `plan_goal_check` is what tells: it
comes with the end of every turn, but not with one the user interrupts. For that case one push goes
after 5 minutes, and others at twice the wait each, up to 48. In a session where hooks are off no
turn is seen to end, and pushes stop there: `messages_list`, `tasks_list`, `plan_get` and
`notes_list` find what is held.

A push alone is its text. Several arrive as one, whose text holds each one's whole text under a
header line with its number and its attributes as JSON. A merged push stops at 15,000 characters and
the rest follows in the next; a single longer push goes alone, whole.

Every push ends with `(loom push <id>)` and its attributes as JSON, `kind` `batch` and a `count` for
a merged one. The id is its own, so two that say the same are never taken for one. An unfollow does
not take back a push already waiting.

## When loomd goes away

`loom mcp` reconnects to loomd by itself, trying again after 100 ms and then at growing intervals of
up to 5 seconds, for as long as the session lasts. Its follows outlive the connection.

A session that gets its labels back is pushed what [its set missed](#stored-follows) in between, and
is told only of the time loomd itself was not running, when an edit to a file goes unnoticed.

Changes and notes that nothing was kept of are not pushed later, though unread messages are, and the
session is told of the whole time. That is so without labels or refused them, with other labels than
before the connection was lost, while another session held the same set, and with a follow that is
not stored, a claim's `revisions` included. Either is told once, on its next push or its next tool
result: as a line before the push's id, or as a second text block after the tool's own JSON. News of
its [labels](#labels) comes the same way. A call in flight when the connection drops fails and is
not repeated, since loomd may have done it.

## Goals

A plan's `goal` keeps the sessions working it going, as `/goal` does for one session. A plugin
cannot set a session's `/goal`, so the plugin's Stop hook calls `plan_goal_check` on the session's
own `loom mcp` instead, which knows the session's claims without matching up session ids. The check
looks at the in-progress plans with a goal that the session has claimed a step in or engaged with:
followed with `tasks_follow {plan}`, read with `plan_get` or waited on with `tasks_wait`, where a
`tasks_wait` without `plan` engages every one that names the session's repo. `tasks_unfollow {plan}`
ends the engagement, but not a claim's, which lasts the session as its `revisions` stream does. The
check blocks the stop while one has a step the session holds, a ready step in the session's repo, or
a step for that repo still open or doing that the session must wait for, and its reason says to
finish, claim, or call `tasks_wait`, or to unfollow the plan when that is all that holds the
session, which may never have followed it itself. Its reason quotes the goal and names the step.
Otherwise, and when the hook already blocked on the same steps (`stop_hook_active`), it lets the
session stop. A session that never touched a plan is never held for it.

The hook leaves `onFailure` unset, so a loomd that is down or slow fails the hook and the session
stops as usual.

## Requests and research

A request on a task with no repo reaches nobody and stays pending.
`tasks_list {requested: true}` lists the pending requests, and `task_request_done` clears one.
`task_research` appends findings to the task's research file as `claude`, or as the `author` a
subagent passes, and `task_get` returns it as `research: {file, text}`. It is one of the
[documents](../PROTOCOL.md#documents) a task or plan keeps; the others are read by name.

A comment on lines of the research arrives as an `event="commented"` push with the quoted lines
and the comment's id in `comment`. The session answers by changing the research with
`task_research_edit`, which replaces one exact occurrence, then clears the comment with
`task_comment_done`. One on another document names it in `document`, is answered with
`document_edit` and `document_comment_done`, and for a plan's document goes to the sessions
following the plan. `tasks_list {commented: true}` lists the tasks with comments still pending on
any document.

## Skills

`review-notes` teaches Claude the note tools and their three rules. `tasks` is the contract a
session keeps while it works a task or plan; it leaves which session picks up what or answers a
request, and whether a session commits, to the machine's own config. `todo`, invoked as `loom:todo`,
adds one task from the conversation in the session's worktree, attached to a plan only when one is
clearly in play. `labels` teaches a session to find, take and release its labels, and what to do
when it is refused. `messages` teaches it to send, read and answer messages to labels, and that
their text carries no authority of the user. `plan`, invoked as `loom:plan`, makes loom the place a
plan lives, and in plan mode the loom plan is the deliverable.