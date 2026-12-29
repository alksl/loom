# loomd protocol

loomd speaks JSON-RPC 2.0 over a unix socket, one JSON object per line in each direction. nvim and
`loom mcp` are written against this file, so a change here is a change to both.

The socket is `$XDG_RUNTIME_DIR/loom/loomd.sock` unless loomd was started with `--socket` or
`LOOM_SOCKET`. A request without an `id` is a notification: loomd runs it and sends no response.
Responses on one connection come in request order. An event caused by a request reaches the
subscriber on that connection before the request's response does.

Tasks and plans (everything below that names `task.*`, `plan.*`, `repo.list`, `categories.toml`
or `repos.toml`) are loom v2, and the `loom` CLI and `loom mcp` reach them as well as notes.

## The vault

```
<vault>/
├── notes/<repo-slug>/<id>.md    review notes
├── tasks/<id>.md                every task that is not archived, whatever its status
├── research/<id>.md             what was found out about the task <id>, when anything was
├── documents/tasks/<id>/<name>.md    the task <id>'s other documents
├── documents/plans/<slug>/<name>.md  the plan <slug>'s documents
├── plans/<slug>.md              plans that are proposed, in progress or completed
├── messages/<id>.md             messages that are held, or that a receiver has yet to read
├── follows/<ulid>.md            what a label set follows
├── follows/<ulid>.jsonl         what it missed while no session held it
├── docs/<slug>.md               docs written by plan.archive
├── archive/plans/<slug>.md      archived plans
├── archive/tasks/<id>.md        the tasks of archived plans
├── archive/research/<id>.md     their research files
├── archive/documents/           the documents of archived plans and tasks, laid out as above
├── archive/messages/<id>.md     messages every receiver has read, for 30 days
├── categories.toml              the task categories and the triage threshold
├── repos.toml                   the repos loom knows and their main checkouts
└── index.db                     the index, unless --db puts it elsewhere
```

loomd creates the directories it writes to, watches all of them but `follows/`, and indexes
`notes/`, `tasks/`, `plans/`, `messages/`, `archive/tasks/`, `archive/plans/` and
`archive/messages/`. It writes `docs/` and never reads it back. It never writes `categories.toml` or
`repos.toml`, and reads each afresh for each request that needs it. A missing `categories.toml`
means no categories and the default threshold; a missing `repos.toml` means no repos, and any repo
name is accepted.

Every file loomd indexes is YAML front matter between `---` lines, then a markdown body, as a note
is. A method writes only the fields it changes, and leaves the body and every other field
byte-for-byte as they were, the way `note::write_owned` splices a note's `status`, `replies` and
`anchor`. The same mtime check guards each write, and a write that keeps losing the race fails
with `-32005`. A field changed by hand in nvim is taken as the person's, as with notes.

### The note file

```markdown
---
id: 01JCX…
kind: review
created: 2026-11-14T10:02:00Z
repo: { remote: git@example.com:acme/shop.git, worktree: /src/shop-feat, branch: feat }
anchor:
  type: range            # range | file | message
  path: lib/cart.rb
  start: 39
  end: 40
  rev: 4f2a9c1e07…       # absent means the working tree
  subject: Apply discounts before tax
  state: ok              # ok | drifted | orphaned
  snippet: |
    items.sum(&:price).
    then { |total| total - discount }
status: open             # open | addressed
replies:
  - { author: claude, at: 2026-11-14T10:20:00Z, body: "Staged a fixup on 4f2a…" }
---
This drops the discount when the cart is empty.
```

`range` covers working-tree and pinned-commit notes. `file` is a note on a whole file at a commit,
with no snippet. `message` is a note on a commit message, located by its snippet.

Refresh relocates each anchor by its snippet. A `drifted` anchor's snippet is no longer found in the
file, or matches in more than one place. When an anchor's `rev` is off the branch, refresh looks for
a commit on the branch with the same `subject` and re-pins to it; if none matches, the anchor is
`orphaned`.

### The task file

```markdown
---
id: 01JD2F8K6T3W9Q4N7B5X0C1M2P
created: 2026-11-15T09:12:00Z
title: "Review requested: acme/shop#412"
status: open             # open | doing | done | dropped
source: github
external_id: "9876543210"
key: "github:acme/shop#412"
links: []                # other sources' {source, external_id} that joined by key
url: https://example.com/acme/shop/pull/412
upstream: open           # open | draft | merged | closed
repo: acme/shop
worktree: null
category: review
triage: { by: rule, confidence: null }   # rule | model | claude | person
tags: [review_requested]
priority: normal         # low | normal | high | urgent
plan: null
parent: null
blocked_by: []
claimed_by: null
claimed_at: null
locked: []               # fields an upsert leaves alone: status, category
request: null            # {by, at, body} while someone is waiting on a session
comments: []             # {id, document?, by, at, body, start, end, snippet} on documents
replies: []
---
Someone asked for a review of the discount change.
```

Each field, its type, and who writes it. A **source** writes through `task.upsert`; a **person or
agent** writes through `task.add`, `task.set` or by hand; **loomd** writes the rest. A nullable
field is `null` when unset, and a list is `[]`.

- `id`, ULID. loomd, at creation. The file name is `<id>.md`.
- `created`, UTC RFC 3339 to the second. loomd, at creation.
- `title`, string, required. The creator. On a task with a `source`, every upsert rewrites it.
- `status`, `open`, `doing`, `done` or `dropped`. A person or agent, through `task.set`,
  `task.claim` and `task.release`. A source moves it only through `upstream`, and only while
  `status` is not in `locked`.
- `source`, string or null, such as `github`. The creator; it never changes.
- `external_id`, string or null, the item's id at the source. The creator; it never changes. It is
  set exactly when `source` is.
- `key`, string or null: a canonical id for the upstream item, so upserts from several sources
  join one task. The source chooses it; for a pull request or issue the recommended form is
  `<forge>:<owner>/<name>#<number>`, such as `github:acme/shop#412`. An upsert sets it when it
  creates the task, or fills it on a task that has none while no other task in `tasks/` holds it.
  It is unique among the tasks in `tasks/` that have one.
- `links`, list of `{source, external_id}`: the pairs of the other sources that joined this task by
  `key`. loomd, through `task.upsert`. A task's `(source, external_id)` and its links are the pairs
  that point at it, and each pair points at one task across `tasks/` and `archive/tasks/`.
- `url`, string or null. The creator. On a task with a `source`, every upsert that gives it
  rewrites it.
- `upstream`, `open`, `draft`, `merged`, `closed` or null: the item's state at its source, where
  `draft` and `merged` are for pull requests. The source, at every upsert that gives it. `open` and
  `draft` are the open side, `merged` and `closed` the done side. While `status` is not in
  `locked`, an upsert that moves `upstream` onto the other side, or from null onto either, also
  sets `status`: `open` on the open side, `done` on the done side. A move within one side, such as
  `draft` to `open`, leaves `status` alone.
- `repo`, string or null, the repo's name, such as `acme/shop`. The creator or `task.set`; while
  `repos.toml` defines repos, a name these give must be in it. When a task is given a `worktree` and
  no `repo`, it gets the name of the worktree's repo, as [repos.toml](#repostoml) says, if that has
  one.
- `worktree`, absolute path or null. The creator or `task.set`. loomd resolves it to the top of its
  git worktree, as `note.add` does.
- `category`, string or null, a name from `categories.toml`. A source (as a rule), the local model,
  or a person or agent through `task.set`. Written together with `triage`. A source's rule only
  fills an empty category; it never replaces one, whoever set it.
- `triage`, `{by, confidence}` or null, null exactly when `category` is. `by` is `rule` (written by
  an upsert), `model` (the local model), `claude` (a Claude session) or `person`. `confidence` is
  a number from 0 to 1, or null for certain; only `model` sets one.
- `tags`, list of strings. The creator and `task.set`. An upsert adds its tags to the list and
  never removes one.
- `priority`, `low`, `normal`, `high` or `urgent`, default `normal`. The creator and `task.set`. An
  upsert sets it only when it creates the task.
- `plan`, plan slug or null. The creator, `task.set` or `plan.expand`.
- `parent`, task id or null. A task in the same plan, so a task with a `parent` has a `plan`.
  Written with `plan`.
- `blocked_by`, list of task ids. The creator and `task.set`. `task.claim` refuses a blocked task
  unless forced, and `task.unblocked` announces a task whose last open blocker closed.
- `claimed_by`, string or null. loomd, through `task.claim`, `task.release` and `task.set`.
- `claimed_at`, UTC RFC 3339 or null, set with `claimed_by`. loomd.
- `locked`, list of `status` and `category`: the fields a person or agent has set, which upserts
  leave alone from then on. loomd adds `status` when `task.add` is given one, or `task.set`,
  `task.claim`, `task.release` or a hand edit changes it. It adds `category` when one of those
  writes it with a `triage.by` of `claude` or `person`. Removing a field by
  hand hands it back to the source.
- `request`, `{by, at, body}` or null: what someone asked a session to do with the task, and null
  when nothing is asked. `by` is who asked, `at` is UTC RFC 3339, and `body` is their text, `""`
  when they gave none. loomd, through `task.request`, which replaces a pending one, and
  `task.set`, which only clears it. loomd takes no view on who answers.
- `comments`, list of `{id, document?, by, at, body, start, end, snippet}`: comments on lines of the
  task's documents that wait on a session. `document` names the document, and is left out on a
  comment on the research. `id` is a ULID, `by` who wrote it, `at` UTC RFC 3339, and `body` their
  text. As on a note's anchor, `snippet`, the commented lines' text, is authoritative and `start`
  and `end`, 1-based lines of the document, are a hint. loomd, through `document.comment` and
  `task.comment`, which append one, and `document.comment_done` and `task.comment_done`, which
  remove one.
- `replies`, list of `{author, at, body}`, as on a note. loomd, through `task.reply`.
- The body, markdown. The creator, `task.set` or a hand edit. An upsert writes it only when it
  creates the task.

### Documents

A task or a plan, the document's **owner**, keeps any number of named documents: plain markdown
with no front matter, kept out of the owner's body and replies. A document exists once something is
written to it. `document.append` appends a section, `document.edit` changes text in place, and a
person may edit the file freely:

```markdown
## Where it fails

_scout, 2026-11-20T12:54:00Z_

The discount is dropped in `Cart#total` when the cart is empty.
```

A name follows the pattern of a plan's `slug`, so it cannot hold a separator or a dot, and a file
whose name does not is no document. The document named `research` holds what was found out about its
owner, and is the one `task.get` and `plan.get` return in full. A task's is `research/<id>.md`,
which `task.research` and `task.research_edit` write as well; a `research.md` under
`documents/tasks/<id>/` is ignored.

Deleting a plan's file by hand leaves its documents, and putting the file back finds them again. No
new plan inherits them: `plan.add` refuses the slug while a file is left in
`documents/plans/<slug>/` or `archive/documents/plans/<slug>/`.

### The plan file

```markdown
---
slug: loom-tasks
created: 2026-11-15T09:00:00Z
title: "loom v2: tasks, plans and triage"
status: proposed         # proposed | in_progress | completed | archived
revision: 0
goal: Checkout totals include tax in every region
repos: [acme/shop]
doc: null
comments: []
replies: []
---
The overview: why the plan exists and how its steps fit together.
```

- `slug`, `[a-z0-9]+(-[a-z0-9]+)*`, at most 64 bytes. `plan.add`; it never changes. The file name
  is `<slug>.md`.
- `created`, UTC RFC 3339. loomd, at creation.
- `title`, string. `plan.add`, `plan.set` or a hand edit.
- `status`, `proposed`, `in_progress`, `completed` or `archived`. loomd, through `plan.start`,
  `plan.complete` and `plan.archive`, which are the only moves:
  `proposed` → `in_progress` → `completed` → `archived`.
- `revision`, integer, 0 when absent. loomd counts the changes to the plan's content with it: each
  request, or save from outside loomd, that changes `title`, `body`, `goal`, `repos`, `doc` or
  `replies`, or that adds a step to the plan, drops one, deletes one, or changes a step's `parent`
  or `plan`, adds one, once. Claims, releases and other status moves only change `progress` and
  leave it alone, and so does a plan's creation or archiving. A save from outside loomd is bumped by
  splicing the new value into the file, as loomd's other writes are.
- `goal`, string or null. One sentence saying when the plan is met. `plan.add`, `plan.set` or a hand
  edit.
- `repos`, list of names, the repos the plan touches. `plan.add`, `plan.set` or a hand edit; while
  `repos.toml` defines repos, the methods take only repos in it. They read as what the repos
  [go by now](#repostoml), each listed repo once, and `plan.set` with those leaves the stored ones.
- `doc`, absolute path or null. Before archiving it is where the plan wants its doc, a file in a
  repo, set by `plan.add`, `plan.set` or by hand; null means `docs/<slug>.md` in the vault.
  `plan.archive` sets it to the absolute path it wrote, and that is the archived plan's pointer to
  its doc.
- `comments`, comments on lines of the plan's documents, as on a task. loomd, through
  `document.comment` and `document.comment_done`.
- `replies`, list of `{author, at, body}`, as on a task. loomd, through `plan.reply`.
- The body is the overview. `plan.add`, `plan.set` or a hand edit.

The plan's steps are the tasks whose `plan` is its slug. Those without a `parent` are the top
level, and each task's children are the tasks whose `parent` is its id. Siblings are ordered by id,
which is creation order. Progress is computed from the tree and never stored.

### The message file

```markdown
---
id: 01MAD…
created: 2026-12-22T09:00:00Z
from: { by: "claude-01MAC…@/src/shop", labels: [colour=green], stated: false }
to: [fruit=pear]
refs:
  - { type: task, id: 01JD2F… }
  - { type: path, path: /src/shop/lib/cart.rb }
reply_to: null
expects_answer: true
answered: null           # {at, message} once somebody replied
receivers:
  - { labels: [colour=red, fruit=pear], pushed: null, read: null }
archived: null
---
Which tax applies to an empty cart?
```

- `id`, ULID, and `created`, UTC RFC 3339 to the second. The file name is `<id>.md`.
- `from`, the sender: the name in `by`, the [labels](#labels) its connection held, and `stated`,
  true when the sender only said who it is and holds no labels loomd knows of. A file that leaves
  `stated` out is read as true.
- `to`, the labels it was sent to, at least one. Only an archived reply that reached nobody has
  none.
- `refs`, what it refers to, each `{type: task, id}`, a plan's step included, `{type: plan, slug}`,
  `{type: note, id}`, `{type: message, id}` or `{type: path, path}` with an absolute path. What a
  reference names may be gone later.
- `reply_to`, the id of the message this one answers, or null.
- `expects_answer`, whether the sender waits for a reply.
- `answered`, `{at, message}` from the first reply, whose id is `message`, or null.
- `receivers`, one entry for each label set it reached, with when it was first `pushed` to a session
  holding the set and when one marked it `read`, each null until then. A message without receivers
  is **held**.
- `archived`, when the last receiver read it, or null.
- The body is the message, and cannot be blank.

A file that breaks one of these rules is logged and left alone, as one that does not parse is.

### The follows file

```markdown
---
labels: [colour=green]
worktrees: [/src/shop-feat]
tasks: [{ plan: cart-fix }, { repo: acme/shop }]
dirs: [/src/shop]
free_since: 2026-12-22T10:41:09.512Z
---
```

- `labels`, the set it belongs to, of which there is one file.
- `worktrees`, the git worktrees whose new notes the set is pushed.
- `tasks`, the task streams, each one of `{needs_triage: true}`, `{category}`, `{plan}` and
  `{repo}`, a repo's name in lowercase. The file keeps the name it was written with.
- `dirs`, where the sessions ran that held the set since it was last free. The notes of those
  worktrees are the set's own.
- `free_since`, when the last session holding the set left, and null while one holds it. loomd
  sets a null one to the time it starts.

A set gets its file with the first take of it. Beside it, `<ulid>.jsonl` has what the set missed
while no session held it, a JSON object a line, oldest first:

- `{id, at, content, meta}`, a change that a session with the set would have been pushed, as one
  line of at most about 300 characters and the push's attributes. Messages are not among them, as
  they are kept already.
- `{dropped}`, how many more are gone: loomd keeps the newest 200, and counts one it could not
  write.

loomd appends to that file without syncing it, so a crash of the machine may lose the last lines. A
line that does not parse is skipped.

A set nobody has held for 30 days is let go: loomd deletes both files, looking for such sets when it
starts and every hour. A session that takes the labels later follows nothing, and is not told.
Archiving a plan ends every set's follow of it, while the follow of a worktree that is gone stays.

loomd reads these files when it starts and does not watch them, so an edit by hand counts from the
next start and is lost if loomd writes the file before that. One that does not parse is logged and
left alone.

### categories.toml

```toml
[triage]
threshold = 0.7          # confidence below this needs triage; 0.7 when absent

[[category]]
name = "review"
description = "Someone asked me to review a pull request."
examples = ["Review requested: acme/shop#412"]

[[category]]
name = "ci"
description = "A build of mine failed."
```

`name` and `description` are required, `examples` is optional, and names are unique. The rules, the
local model and a session that triages all read this list. loomd rereads the file when it changes.
When the file defines categories, every method that writes `category` rejects a name not in it with
`-32602`. When it is missing, any name is accepted.

A task **needs triage** when it has no `category`, when the file defines categories and its
`category` is not one of them, or when `triage.confidence` is below `threshold`. With no
categories defined, any category counts as triaged. loomd computes this when it is asked, from the
file as it is now; changing the threshold fires no events.

### repos.toml

```toml
[[repo]]
name = "acme/shop"
path = "/home/me/code/shop"     # the main checkout, absolute
description = "The storefront."
aliases = ["acme/store"]        # other names it is found by

[[repo]]
name = "infra"
path = "/home/me/code/infra"
```

`name` and `path` are required, `description` and `aliases` optional. Every name and alias is one
repo's alone, ignoring ASCII case, and is neither blank nor reads as a path. `path` is absolute, and
no two repos have the same. A file that breaks one of these rules is refused with `-32004`. loomd
rereads the file when it changes.

A listed repo goes by its `name`, whatever its remote says. Any other repo goes by the last two path
segments of its default remote, `<owner>/<name>`, without `.git`; a remote such as `../shop` gives
none. A checkout is matched to `path` by its git common directory, so every worktree of a listed
repo is that repo, with or without a remote.

A name is looked up ignoring ASCII case: first as a listed name, then as an alias, then as the name
that the remote of a listed checkout gives. Where the remotes of several give the same one, the
first in the file has it, unless another has it as an alias. So `aliases` is needed only for a name
the remote does not give: that of a fork, of a repo with no checkout here, or an earlier one.

The names that tasks and plans are stored under are looked up whenever they are read or compared,
and their files are never rewritten for it. So when a repo with the remote name `acme/shop` is
listed as `shop`, its tasks show as `shop` at once, and a filter finds them by either name. A listed
name is known only while it is in the file. When you rename an entry, add its old name to its
`aliases`, or the tasks stored under that name are no longer the repo's. After an entry is taken
out, they stay under that name until a new entry has it as its name or an alias.

While the file is refused, a method that checks a repo against it, or is given one as a path, fails.
The rest goes by the names of the last good file, or after a restart as if there were none. loomd
logs the error once for each change of the file.

When the file defines repos, `plan.add` and `plan.set` reject a `repos` entry not in it, and every
write of a task's `repo` (`task.add`, `task.set` and the Steps of `plan.add` and `plan.expand`)
rejects a name not in it, all with `-32602`. A repo a task takes from its `worktree`, and
`task.upsert` from a source, are not checked. When the file is missing, any name is accepted.

## Shapes

**Note** is a note file as `loom note inspect` prints it, plus `file`, the absolute path of the note
file:

```json
{
  "id": "01JCXA7Q3M2V9KX4T8E6RZ0B1N",
  "file": "/home/me/.local/share/loom/notes/acme-shop/01JCXA7Q3M2V9KX4T8E6RZ0B1N.md",
  "kind": "review",
  "created": "2026-11-14T10:02:00Z",
  "repo": {"remote": "git@example.com:acme/shop.git", "worktree": "/src/shop-feat",
           "branch": "feat"},
  "anchor": {"type": "range", "path": "lib/cart.rb", "start": 39, "end": 40,
             "rev": "4f2a9c1e07…", "subject": "Apply discounts before tax", "state": "ok",
             "snippet": "items.sum(&:price).\n"},
  "status": "open",
  "replies": [{"author": "claude", "at": "2026-11-14T10:20:00Z", "body": "Staged a fixup."}],
  "body": "This drops the discount when the cart is empty.\n"
}
```

`anchor.type` is `range`, `file` or `message`, with the fields the
[note file](#the-note-file) section gives each. A `range` without `rev` is on the working tree.
Timestamps are UTC RFC 3339 to the second.

**Entry** is a note as the index knows it, enough to open the file and jump to the anchor.
`path`, `start` and `end` are `null` when the anchor type has none:

```json
{"id": "01JCX…", "file": "/…/01JCX….md", "worktree": "/src/shop-feat", "path": "lib/cart.rb",
 "start": 39, "end": 40, "state": "ok", "status": "open"}
```

**Task** is a task file as `loom task inspect` prints it (every front-matter field, and the body as
`body`), except that `comments` holds only the ones on the research, plus `file` and three fields
loomd computes: `needs_triage`; `blocked`, true when a task in `blocked_by` is open or doing; and
`archived`, true when the file is in `archive/tasks/`.

```json
{"id": "01JD2F…", "file": "/…/tasks/01JD2F….md", "created": "2026-11-15T09:12:00Z",
 "title": "Review requested: acme/shop#412", "status": "open", "source": "github",
 "external_id": "9876543210", "key": "github:acme/shop#412", "links": [],
 "url": "https://example.com/acme/shop/pull/412",
 "upstream": "open", "repo": "acme/shop", "worktree": null, "category": "review",
 "triage": {"by": "rule", "confidence": null}, "tags": ["review_requested"],
 "priority": "normal", "plan": null, "parent": null, "blocked_by": [], "claimed_by": null,
 "claimed_at": null, "locked": [], "request": null, "comments": [], "replies": [],
 "body": "Someone asked for a review…\n",
 "needs_triage": false, "blocked": false, "archived": false}
```

`task.get`, `task.research` and `task.research_edit` add `research` to the Task: `{file, text}`, the
research file's path and whole text, or `null` when the task has none. They add `documents` as well:
`[{name, comments}]`, sorted by name, for every document the task has, research included, where
`comments` counts the ones on it. No other method or event carries either. They also move each
comment's `start` and `end` to where its snippet is in the research now and add its `state`: `ok`,
or `drifted` when the snippet is gone or occurs more than once, which leaves `start` and `end` as
stored. Nothing of this is written back.

**TaskEntry** is a Task without `body` and `replies`, plus `research`: true when the task has a
research file. Its `comments` holds the ones on every document.

**Plan** is a plan file as `loom plan inspect` prints it, except that `comments` holds only the ones
on the research, plus `file`, `progress` and
`completable`, and with `tree` when a method says so. `progress` counts the tasks in the tree by
status. `completable` is true when the plan is `in_progress` and no task in the tree is open or
doing; it is loomd's suggestion to call `plan.complete`, never a move it makes itself. `tree` is
the top-level steps as TaskEntries, each with `children`, done and dropped tasks included:

```json
{"slug": "loom-tasks", "file": "/…/plans/loom-tasks.md", "created": "2026-11-15T09:00:00Z",
 "title": "loom v2: tasks, plans and triage", "status": "in_progress", "repos": ["acme/shop"],
 "doc": null, "body": "The overview…\n",
 "progress": {"open": 1, "doing": 1, "done": 1, "dropped": 0}, "completable": false,
 "tree": [{"id": "01JD2G…", "title": "Contract", "status": "done", "…": "…", "children": []},
          {"id": "01JD2H…", "title": "File formats", "status": "doing",
           "claimed_by": "claude-01JD2K…@/src/loom-task-files", "…": "…",
           "children": [{"id": "01JD2J…", "title": "Owned writes", "status": "open", "…": "…",
                         "children": []}]}]}
```

A Plan with `tree` also has `research` and `documents`, as `task.get` adds them to a Task.

**PlanEntry** is a Plan without `body`, `replies`, `comments` and `tree`.

**Document** is a document with its whole text. `owner` is the task's id or the plan's slug,
`archived` is true when the owner is, and `comments` are the ones on this document, moved and with a
`state` as `task.get` returns them. A document deleted by hand has `text: null` and is still listed
until its comments are cleared:

```json
{"owner": "01JD2F…", "name": "design", "file": "/…/documents/tasks/01JD2F…/design.md",
 "text": "## Shape\n…", "comments": [], "archived": false}
```

**Message** is a message file, every front-matter field and the body as `body`, plus `file`:

```json
{"id": "01MAD…", "file": "/…/messages/01MAD….md", "created": "2026-12-22T09:00:00Z",
 "from": {"by": "claude-01MAC…@/src/shop", "labels": ["colour=green"], "stated": false},
 "to": ["fruit=pear"], "refs": [{"type": "task", "id": "01JD2F…"}], "reply_to": null,
 "expects_answer": true, "answered": null,
 "receivers": [{"labels": ["colour=red", "fruit=pear"], "pushed": null, "read": null}],
 "archived": null, "body": "Which tax applies to an empty cart?\n"}
```

**MessageEntry** is a Message without `body`.

**Step** is what `plan.add` and `plan.expand` take for each new task: `{title, body?, category?,
triage?, tags?, priority?, repo?, worktree?, blocked_by?}`, the `task.add` params without `plan`,
`parent`, `status`, `source`, `external_id` and `url`. A step that has no `repo`, given or derived
from its `worktree`, gets the plan's when the plan's `repos` names exactly one, and none otherwise.

## Methods

Every `worktree` and `cwd` is resolved through symlinks before it is compared, so any spelling of
the path works.

A `repo`, an entry of `repos` and a Step's `repo` may be any name [the repo is found
by](#repostoml), or the absolute path of any directory in a checkout. loomd replaces it with what
the repo goes by, and then checks, stores and compares that. A path that gives no name fails with
`-32003`. A relative path that is `.` or `..`, or starts with `./` or `../`, fails with `-32602`;
any other, such as `a/b`, is read as a name.

- **`note.add {worktree, anchor, body, kind?}`** → Note. `worktree` may be any directory inside a
  git worktree. `anchor` is an anchor without `state`. loomd fills in `id` (a ULID), `created`,
  `repo` (the worktree's top, its default remote's URL or `""`, and its branch or `"HEAD"`),
  `status: open`, `anchor.state: ok` and empty `replies`. If the anchor has a `rev` but no
  `subject`, loomd records that commit's subject, so refresh can find the commit again after a
  rebase. `kind` defaults to `review`. The file goes in `notes/<repo-slug>/<id>.md`.
- **`note.list {worktree?, path?, status?}`** → [Entry], oldest first. Each filter left out matches
  everything. `path` is the anchor's repo-relative path.
- **`note.get {id}`** → Note.
- **`note.rm {id}`** → `null`. Deletes the note file.
- **`note.reply {id, author, body}`** → Note. Appends a reply stamped with the current time.
- **`note.set_status {id, status}`** → Note. `status` is `open` or `addressed`.
- **`note.refresh {worktree}`** → `{changed: [Note], failed: [{id, file, message}]}`. Relocates the
  anchor of every note in the worktree, and rewrites only the notes whose anchor changed.
- **`index.rebuild {}`** → `{indexed, skipped}`. Drops the index and reindexes every note, task,
  plan and message file, returning how many it indexed and how many failed to parse. loomd logs
  each skipped file.
- **`subscribe {cwd?}`** → `{started}`, from when on this loomd has known of every change to the
  vault, as UTC RFC 3339 to the millisecond. A client that lost its connection tells by it whether
  loomd ran on. Starts sending this connection events: for notes and tasks
  whose worktree contains `cwd`, or for everything when `cwd` is left out. Subscribing again
  replaces the filter, and the subscription ends with the connection. [Events](#events) says
  which subscribers each event reaches.

reply, set_status and refresh rewrite only `status`, `replies` and `anchor`, and keep a body saved
in nvim while they wrote.

### Tasks

Writing to an archived task fails with `-32013`; `task.get` and `task.list` still read it. Every
id in `parent` and `blocked_by` must name an existing task (`-32001`), and a `parent` must be in
the same plan and not make a cycle (`-32602`). In `task.set`, a key left out keeps its value and
`null` clears a nullable field.

- **`task.add {title, body?, status?, source?, external_id?, url?, repo?, worktree?, category?,
  triage?, tags?, priority?, plan?, parent?, blocked_by?, by?}`** → Task. For a person or an agent;
  sources use `task.upsert`. loomd fills in `id`, `created` and empty `replies`, and writes
  `tasks/<id>.md`. `status` defaults to `open`. `source` and `external_id` come together or not at
  all, and a pair that already points at a task, as its creator's or as a link, fails with
  `-32010`. `triage` defaults to
  `{by: "person", confidence: null}` when `category` is given; `loom mcp` passes
  `{by: "claude"}`. `plan` must name a plan that exists (`-32001`) and is not archived (`-32013`).
  `by` names the writer, echoed on the `plan.changed` the write causes, as in `plan.set`.
- **`task.upsert {source, external_id, key?, title, url?, upstream?, body?, repo?, worktree?,
  category?, tags?, priority?}`** → `{created, changed, task}`: whether the task is new, the names
  of the fields this call changed, and the Task. It finds its task by the pair first, as creator or
  link, then by `key` among the tasks in `tasks/`, so running a source twice adds nothing and two
  sources with one `key` share a task; a task found by `key` adds the pair to its `links`. With no
  match it creates a task with every field given, `status` from `upstream` (`merged` or `closed`
  makes it `done`, anything else `open`), and `triage: {by: "rule"}` when `category` is given. On an
  existing task it rewrites `title`, rewrites `url` and `upstream` when they are given (a key
  left out keeps its value, and `null` clears it), moves `status` when `upstream` crosses
  sides while `status` is not locked, adds `tags`, and fills an empty, unlocked `category` with
  `triage: {by: "rule"}`. It never writes `claimed_by`, `body`, `priority`, `repo`, `worktree`,
  `request` or a locked field after creation. A match on an archived task, which only the pair
  can find, changes nothing and returns it with `created: false` and `changed: []`.
- **`task.get {id}`** → Task with `research`, archived or not.
- **`task.list {status?, category?, plan?, source?, repo?, worktree?, claimed_by?, claimed?,
  needs_triage?, requested?, commented?, archived?, ready?}`** → [TaskEntry], oldest first. `status`
  is one status or a list of them, and defaults to `["open", "doing"]`. `archived` defaults to
  `false`, which lists `tasks/`; `true` lists `archive/tasks/` instead, and then `status` defaults
  to every status. `claimed: false` lists only tasks without `claimed_by`, and `true` only those
  with one; `requested` does the same for `request`, and `commented` for a non-empty `comments`.
  Every other filter left out matches everything; `repo` matches a task stored under any name of
  that repo, ignoring ASCII case, and `worktree` matches the task's worktree exactly, after
  resolving.
  `ready: true` lists only the tasks a claim would take now: open, unclaimed, not `blocked`, and in
  no plan or one that is `in_progress`.
- **`task.set {id, title?, body?, status?, url?, repo?, worktree?, category?, triage?, tags?,
  priority?, plan?, parent?, blocked_by?, request?, by?}`** → Task. Writes the fields given and
  nothing else. Setting `status` or `category` adds it to `locked`; `triage` defaults as in
  `task.add`, and a `triage.by` of `model` or `rule` leaves `category` unlocked. Setting `status` to
  `open`, `done` or `dropped` clears `claimed_by` and `claimed_at`. `tags` replaces the list. A
  `repo` that the task's reads as already leaves the stored one. `request` may only be `null`, which
  clears a pending request and is how a session says it has answered; anything else fails with
  `-32602`. `by` works as in `task.add`.
- **`task.claim {id, by, force?}`** → Task. Atomic: of two claims, one wins and the other gets
  `-32006`. Sets `claimed_by: by`, `claimed_at`, and `status: doing`, and locks `status`. Claiming a
  task that `by` already holds succeeds and changes nothing. Otherwise the checks run in this order:
  `-32012` when the task is done or dropped, `-32007` when its plan is not `in_progress`, `-32014`
  while it is `blocked`, with a message naming each open blocker's id, title and holder, and
  `-32006` when someone else holds it. `force: true` skips the blocked check, for a person
  overriding the order. A task outside any plan is claimable whenever it is open or doing. `by` is
  opaque to loomd and compared exactly; by convention it is `<session>@<worktree>`, and `loom mcp`
  uses `claude-<a ULID it makes at start>@<its worktree>`.
- **`task.release {id, by?}`** → Task. Clears `claimed_by` and `claimed_at`, and moves a `doing`
  task back to `open`, locking `status`. With `by`, it fails with `-32006` unless `by` holds the
  claim; without `by` it clears anyone's. Releasing an unclaimed task changes nothing. `loom mcp`
  releases its own claims when it exits cleanly, by `task.list {claimed_by}` and a release of each.
  Claims have no TTL.
- **`task.reply {id, author, body}`** → Task. Appends a reply stamped with the current time.
- **`task.request {id, by, body?}`** → Task. Sets `request` to `{by, at: now, body}`, replacing a
  pending one, and sends `task.requested`. It works on a task in any status.
- **`task.comment {id, by, body, start, end, snippet}`** → Task. Appends `{id: new ULID, by, at:
  now, body, start, end, snippet}` to `comments` and sends `task.commented`. An empty `body` or
  `snippet`, or a task with no research file, fails with `-32602`.
- **`task.comment_done {id, comment}`** → Task. Removes the comment with id `comment` from
  `comments`, and is how a session says it has answered it. An unknown comment fails with `-32001`.
- **`task.research {id, author, body, heading?}`** → Task with `research`. Appends a section to the
  task's research file, creating it on first use: a `## <heading>` line, an `_<author>, <now>_`
  line, then `body`. `heading` is one line (`-32602`) and defaults to the current time. The task
  file is not written.
- **`task.research_edit {id, old, new}`** → Task with `research`. Replaces the one occurrence of
  `old` in the task's research file with `new`. An empty `old`, or one that occurs zero or several
  times, fails with `-32602` and leaves the file alone. The task file is not written. Both research
  methods, `task.comment` and `task.comment_done` are the `document.*` ones for the task's document
  `research`.
- **`category.list {}`** → [`{name, description}`], the categories of `categories.toml` in the
  file's order, so a client can offer them; `[]` when the file is missing or defines none.

- **`repo.list {}`** → [`{name, path, description, worktrees, missing}`], the repos of
  `repos.toml` in the file's order; `[]` when the file is missing. `description` is null when the
  file gives none. `worktrees` lists every worktree of the repo at `path`, resolved, the main one
  first and the linked ones by path. A `path` that does not exist gives `missing: true` and
  `worktrees: []`; one that exists but is not a git repo gives `worktrees: []` and an `error`
  string with the git error, a key no other entry has.
- **`repo.get {repo}`** → `{name, names, listed, unread}`: what a repo goes by, the other names it
  is found by, and whether `repos.toml` lists it. A name that is not listed is returned as given.
  `unread` is true while `repos.toml` is refused and loomd has read no good one since it started, so
  the repo may be listed under another name; a checkout with no other name then fails with `-32004`.
- **`worktree.get {worktree, archived?}`** → `{worktree, repo, tasks: [TaskEntry]}`: the git
  worktree that holds the directory `worktree`, its repo or null, and every task whose `worktree` is
  that one, whatever its status, oldest first. `archived: true` adds the tasks in `archive/tasks/`.
  Each entry also has `step_of`, `{slug, title, status}` of the plan the task is a step of, or null.
  A task that only has the same `repo` is not listed, nor is one in a worktree nested in this one,
  and `tasks` is `[]` when there is none to list. A directory outside git fails with `-32003`,
  except that the top of a deleted worktree succeeds, with `repo: null`, when there is a task to
  list. A relative path fails with `-32602`.

### Documents

`owner` is a task's id or a plan's slug. One that is neither fails with `-32001`, and one that is
both with `-32002`. A task file or plan file written by hand can hold any id or slug, but one that
is not a plain file name (`..`, empty, or with a `/`) can have no documents, research included:
every method here, `task.get`, `task.research`, `task.research_edit`, `task.comment`,
`task.comment_done`, `plan.get`, `plan.expand` and `plan.archive` refuse it with `-32602` before
they read or write a document, and so does archiving a plan with such a step. A `name` that is not a
document name fails with `-32602`. Documents of an archived owner can be read, and writing or
commenting on one fails with `-32013`. Appending and editing leave the task or plan file alone, and
nothing here changes a plan's `revision`.

- **`document.get {owner, name}`** → Document. Fails with `-32001` when the owner has no such
  document.
- **`document.append {owner, name, author, body, heading?}`** → Document. Appends a section,
  creating the document on first use: a `## <heading>` line, an `_<author>, <now>_` line, then
  `body`. `heading` is one line (`-32602`) and defaults to the current time.
- **`document.edit {owner, name, old, new}`** → Document. Replaces the one occurrence of `old` with
  `new`. An empty `old`, or one that occurs zero or several times, fails with `-32602` and leaves
  the document alone.
- **`document.comment {owner, name, by, body, start, end, snippet}`** → Document. Appends
  `{id: new ULID, document: name, by, at: now, body, start, end, snippet}` to the owner's
  `comments`, without `document` when that is `research`, and sends `task.commented` or
  `plan.commented`. An empty `body` or `snippet`, or a document that does not exist, fails with
  `-32602`.
- **`document.comment_done {owner, name, comment}`** → Document. Removes the comment with id
  `comment`, and is how a session says it has answered it. One that is not on this document fails
  with `-32001`.

### Plans

Writing to an archived plan fails with `-32013`.

- **`plan.add {slug, title, body?, goal?, repos?, doc?, steps?}`** → Plan with `tree`. Writes
  `plans/<slug>.md` with `status: proposed`, then one top-level task per Step, in order. A slug
  that is taken, live or archived, or that an earlier plan's [documents](#documents) are still filed
  under, fails with `-32010`, and one that doesn't match the slug
  pattern with `-32602`. `doc` must be absolute.
- **`plan.get {slug}`** → Plan with `tree`, archived or not.
- **`plan.set {slug, title?, body?, goal?, repos?, doc?, revision?, by?}`** → Plan. Writes the
  fields given and nothing else, as `task.set` does: a key left out keeps its value, and `null`
  clears `goal` or `doc`. `doc` must be absolute (`-32602`). A plan has no source, so nothing is
  locked. Allowed in every status but `archived`. With `revision`, it fails with `-32015` unless
  that is the plan's current revision. `by` names the writer, echoed on the `plan.changed` it
  causes.
- **`plan.reply {slug, author, body, by?}`** → Plan. Appends a reply stamped with the current time.
- **`plan.list {status?, repo?}`** → [PlanEntry], oldest first. `status` is one status or a list,
  and defaults to `["proposed", "in_progress", "completed"]`. `repo` matches plans whose `repos`
  holds any name of that repo, ignoring ASCII case.
- **`plan.expand {slug, parent?, steps, revision?, by?}`** → Plan with `tree`. Adds one task per
  Step, in order, under `parent` or at the top level when it is left out. `parent` must be a task
  in this plan (`-32602`). The plan must be `proposed` or `in_progress`; otherwise it fails with
  `-32007`. `revision` and `by` work as in `plan.set`.
- **`plan.start {slug}`** → Plan. `proposed` → `in_progress`, which makes its tasks claimable.
  Fails with `-32011` from any other status.
- **`plan.complete {slug}`** → Plan. `in_progress` → `completed`. Fails with `-32007` when the
  plan is not in progress, and with `-32009` while a task in the tree is open or doing; the message
  names those tasks.
- **`plan.archive {slug, body}`** → Plan, archived. `body` is the doc's markdown, distilled by an
  agent from the overview and the replies. Fails with `-32008` unless the plan is `completed`.
  loomd writes `body` to the plan's `doc` path, or to `docs/<slug>.md` when that is null,
  replacing any file there; a repo path is only written, never staged. Then it moves every task of
  the plan to `archive/tasks/`, each with its research file to `archive/research/`, moves the
  other documents of the tasks and the plan to `archive/documents/`, sets the plan's
  `status: archived` and `doc` to the path written, and moves it to `archive/plans/`. A
  failure part-way leaves the plan `completed` in `plans/`, and calling `plan.archive` again
  writes the doc again and moves what is left. A document whose place in the archive is taken stops
  the move with `-32010` rather than replace what is there.

### Labels

A connection can hold one set of labels, which is what a session is addressed by. loomd keeps the
sets in memory, compares them and never interprets them. A set is freed when its connection closes,
so after a restart of loomd every set is free.

A label is `key=value`, split at the first `=`. The key is 1 to 64 characters from `a-z`, `0-9`,
`-`, `_` and `.`; the value is 1 to 128 bytes without whitespace or control characters. A set has
at most 16 labels, each key once, in any order. Anything else fails with `-32602`.

**Holder** is `{by, labels, exclusive, since}`: the name the connection gave, its labels as a list
of `key=value` strings sorted by key, whether it holds the set exclusively, and when it took it.

- **`labels.take {labels, exclusive?, by, dir?}`** → Holder. Replaces the set this connection holds,
  whose own hold is never in the way. `labels` is a list of labels and cannot be empty. It fails
  with `-32016` while another connection holds the identical set exclusively, and with `exclusive:
  true` while another holds the identical set at all. A connection that is refused so holds no
  labels afterwards, whatever it held before; one that sent something invalid keeps what it held.
  `by` is who the connection says it is, as in `task.claim`, and `dir` where its session runs. The
  answer also has `unkept_until`, as UTC RFC 3339 to the millisecond, when another session held the
  set after this `by` last did: what the set missed is kept only [from then on](#follows), and it is
  the present while another still holds it.
- **`labels.release {}`** → `null`, also when the connection held none.
- **`labels.list {labels?}`** → [Holder], in the order they took their sets: every connection whose
  set holds all of `labels`, or every one that holds any when `labels` is empty or left out.

### Follows

What a label set follows is kept in [a file](#the-follows-file), so it holds for every session with
that set, now or later. loomd stores it, and which events are worth telling a session of is the
client's to decide. While no session holds the set, loomd decides by the rules `loom mcp` has, and
keeps what a session would have been pushed. That leaves out a push still waiting in the process of
a session that dies, and an edit made to the vault while loomd is not running.

- **`follow.add {worktrees?, tasks?}`** and **`follow.remove {worktrees?, tasks?}`** → `{labels,
  worktrees, tasks}`: what the set this connection holds follows after the change, which is on disk
  by then. `worktrees` are the tops of git worktrees as absolute paths, and `tasks` are streams as
  in the file. A `repo` can be given as to any method, and is answered as what the repo goes by now;
  one stored under another of its names is the same follow. Naming neither fails with `-32602`, and
  a connection without labels gets `-32017`.

A connection learns what its set follows from `follows.changed`: after each `labels.take` that
succeeds, before the messages waiting for the set, and whenever a session holding the set changes
it.

What the set missed follows the messages, in one `follows.missed`. Of the sessions sharing a set the
first to subscribe and take it gets that, and the next one only if that session loses the set before
it has said that all of it was pushed. loomd forgets a change when told that, so one whose push a
crash hides from loomd is sent twice, and none is lost. A client has to remember what it already
showed, as with messages.

- **`follow.pushed {labels, ids, dropped?}`** → `null`. Says that a client handed its session the
  missed changes with `ids`, and told it of `dropped` more. `labels` is the set they were kept for,
  which the connection may hold no longer. Ids that are gone are skipped.

### Messages

A message is sent to labels, and its receivers are **label sets**, not connections: sessions holding
the identical set are one receiver, and so is a later session that takes that set. A connection
gets messages by the set it holds, so one without labels can send but receives nothing. The
connection that sent a message, known by its `by`, never gets it back, even when it shares the set
with one that does.

A message reaches every distinct set that is held when it is sent and has all of its labels. With no
such set it is held, and the first matching set taken after that becomes its one receiver. A message
that has receivers gains no more.

loomd sends a connection `message.unread` for each message it is to have: when the message is sent,
and again, for every message still unread by its set, after each `labels.take` that succeeds. So a
client that reconnects hears of the same messages again, and has to remember what it already showed.

After a restart of loomd its sessions reconnect over a few seconds. A message sent in that time
reaches only the matching sets that are back, which the result names, and is held when none is.

- **`message.send {by, to, body, refs?, expects_answer?, stated?}`** → MessageEntry plus `outcome`,
  `"sent"` when `receivers` names the sets it reached or `"held"` when there is none yet. `to` is a
  list of at least one label, and `body` cannot be blank (`-32602`). `refs` are as in
  [the message file](#the-message-file), and all but a path must exist (`-32001`). `by` is the
  sender's name, as in `labels.take`; the labels recorded beside it are the ones this connection
  holds. A client that is no session passes `stated: true`, which records the name as only stated,
  with no labels.
- **`message.reply {id, by, body, refs?, expects_answer?}`** → MessageEntry of the reply plus
  `outcome`. The connection must hold a set the message `id` reached and not be its sender
  (`-32017`); an archived message can still be answered. The first reply sets `answered` on that
  message, whether or not it expected one, and every reply marks the replier's own copy read. The
  reply's one receiver is the exact set the sender held, never a larger one: `outcome` is `"sent"`
  when a session holds it now and `"waiting"` when none does. A sender without labels, or a stated
  one, cannot be reached. The reply is then `"stored"`: archived at once, without receivers, and
  found through `answered`.
- **`message.read {ids}`** → [MessageEntry]. Marks each message read by the set this connection
  holds, which settles it for every session holding that set. Nothing else marks one read: not
  getting it, listing it or being sent it. A message already read stays as it is, and an id given
  twice counts once. Fails with `-32017`, marking none of them, when one did not reach this set or
  was sent by this session.
- **`message.pushed {receipts}`** → `null`. Records when a client handed messages to its session,
  each receipt `{id, labels, at}` with the set the message was for. The first time is kept, and a
  message that is gone is skipped. loomd never sets `pushed` itself, since it cannot know what a
  client does with an event.
- **`message.get {id}`** → Message, archived or not.
- **`message.list {held?, unread?, unanswered?, by?}`** → [MessageEntry], oldest first: every
  message in `messages/`, or what one of these picks. More than one of them fails with `-32602`.
  - `held: true`, the held ones.
  - `unread: true`, those the set this connection holds has yet to read, its own left out. Fails
    with `-32017` on a connection without labels.
  - `unanswered: true`, those that expect an answer and have none, archived ones included, sent by
    the set this connection holds, or by the session named `by` when it holds none.

The request that marks a message read by its last receiver also sets `archived` and moves the file
to `archive/messages/`, under the name it has. Should a file of that name be there, or loomd stop in
between, the message stays in `messages/` until loomd starts again. An edit by hand that sets the
last `read` archives the message too.

loomd deletes a message 30 days after `archived`, looking for such files when it starts and every
hour. It leaves alone any whose `archived` is missing or not a time, that a receiver has yet to
read, or that reached nobody and is no reply. A later reply does not restart the 30 days.

A new message file written by hand is sent as if by `message.send`, and one that is still held is
matched again when it is edited. An edit to a message that has receivers is sent to nobody.

### Search

`search` is not part of this contract yet. It is specified here when it is built.

## Events

Events are JSON-RPC notifications. `message.unread`, `follows.changed` and `follows.missed` go only
to the sessions they are for, and the rest of this paragraph is about the others. A note or task
event goes to every subscriber whose `cwd` is inside its worktree, and to every subscriber without a
`cwd`. A task without a worktree, and every plan event, reaches only the subscribers without a
`cwd`. Filtering by category, plan or triage is the client's: `loom mcp` subscribes to everything
and decides what to push. Beside `method`, each has `at`, when loomd sent it, as UTC RFC 3339 to the
second.

An event about a task of a listed repo also has `repo_names`, the other names the repo is found by.
A client matches what it follows against `repo` and those, so that a follow made under an old name
still counts.

The events a client shows people, all but `note.changed`, say what there is to show, so that it
needs no further request: loomd may be gone, or the task deleted, by the time an event is read.

- **`note.added`**, params Note plus `steps`, `[{id, title, plan}]`: the open and doing plan steps
  that point at the note's worktree, for a client that follows their plan. Sent for `note.add`, and
  for a note file that appears in the vault from outside loomd.
- **`note.changed`**, params `{id, file, worktree}`, plus `"deleted": true` when the file is gone.
  Sent once for each write loomd makes (reply, set_status, refresh, rm) and for each save or delete
  made outside loomd, such as nvim writing the file. A client showing the note should reload it.
- **`task.added`**, params Task. Sent for each task `task.add`, `task.upsert`, `plan.add` and
  `plan.expand` create, and for a task file that appears in `tasks/` from outside loomd.
- **`task.changed`**, params `changed`, which names the fields that changed, and the task as it now
  is: a Task without `replies`, `comments`, `needs_triage` and `archived`. A task that is gone is as
  it last was, with `"deleted": true` when its file was removed or `"archived": true` when
  `plan.archive` moved it (`file` is then the new path); `changed` is `[]` for those two. Sent once
  for each write loomd makes and for each save or delete made outside loomd. `changed` is
  `["research"]` when the task's research file changed and the task file did not, and
  `["document:<name>"]` when another of its documents did: for each write loomd makes to it, and for
  a save or delete of the file made outside loomd. A session following a plan watches these for its
  plan's claims and status. A change that only flips a computed field, such as another task's
  `blocked`, sends no `task.changed`; `task.unblocked` covers a `blocked` that clears.
- **`task.needs_triage`**, params Task, plus `"added": true` for a new one. Sent when a task comes
  to be open or doing and in need of triage: a new one that needs it, a write that clears its
  category or lowers its confidence below the threshold, or a reopen of a task that was never
  triaged. It follows the `task.added` or `task.changed` of the same write. A session that triages
  follows this event and answers with `task.set`.
- **`task.unblocked`**, params `{id, title, claimed_by, plan, repo, worktree}`. Sent for each open
  or doing task whose last open blocker just became done or dropped, or was deleted, or was taken
  out of its `blocked_by` by a write to the task itself, after the `task.changed` of that write.
- **`task.requested`**, params Task. Sent for each `task.request`, after the `task.changed` of the
  same write. A session that answers requests follows this event, and clears the request with
  `task.set {request: null}` when it is done.
- **`task.commented`**, params Task plus `comment`, the comment just added, whose `document` names
  the document unless it is the research. Sent for each comment made on a document of a task, after
  the `task.changed` of the same write. A session that answers comments follows this event, revises
  the document, and clears the comment with `document.comment_done`.
- **`plan.commented`**, params Plan plus `comment`, as in `task.commented`. Sent for each comment
  made on a document of a plan, after the `plan.changed` of the same write.
- **`plan.changed`**, params `{slug, file, status, progress, completable, changed, new_steps,
  revision}`, plus `"added": true` for a new plan, `"deleted": true` when the file is gone, or
  `"archived": true` when it moved to `archive/plans/`, and `by` when the request named one.
  `changed` names the plan-file fields written, with `"steps"` when a step was added, dropped,
  deleted or moved, `"research"` or `"document:<name>"` when that document of the plan changed and
  the plan file did not, `"progress"` when the tree's counts moved, and `"revision"` when the
  request made a new revision; it is `[]` for an added or deleted plan. `new_steps` is `{id, title}`
  for each step that came to a plan that was there already, new or moved in from elsewhere.
  `revision` is the plan's revision after the request. Sent once for each request that writes the
  plan file or one of its documents, or changes its `progress`, after that request's task events,
  and for each save or delete made outside loomd.

- **`message.unread`**, params Message plus `receiver`, the label set it is for. Sent only to
  subscribed connections that hold that set, whatever their `cwd`, as [Messages](#messages) says.

- **`follows.changed`**, params `{labels, worktrees, tasks}`, as `follow.add` answers. Sent to a
  subscribed connection that takes the set, and to all holding it after a change, the one that made
  it included. A connection that held labels and lost them, by a release or a refused take, is sent
  it with all three empty.

- **`follows.missed`**, params `{labels, dropped, changes}`: the lines of the set's
  [`<ulid>.jsonl`](#the-follows-file), oldest first, and how many more were dropped. Sent as
  [Follows](#follows) says, and not when there is nothing.

## Errors

The error object is `{code, message}`. The message is for people; clients branch on the code.

- `-32700` parse error: the line is not JSON. The response `id` is `null`.
- `-32600` invalid request: no `"jsonrpc": "2.0"` or no `method`.
- `-32601` method not found.
- `-32602` invalid params: a missing or mistyped field, such as an unknown `status`, a category not
  in `categories.toml`, a repo not in `repos.toml` or given as a path starting with a dot, a bad
  slug, or a `parent` outside the plan.
- `-32603` internal error: the index failed.
- `-32001` no note, task or message has that id, no plan has that slug, or the owner has no such
  document or comment.
- `-32002` more than one file has that id or slug, an `owner` is both a task and a plan, or more
  than one task file has that `(source, external_id)` or `key`; the message names every file.
- `-32003` git: the worktree is not a git worktree, a `rev` does not resolve, or a path given as a
  repo is missing, is in no checkout, or leads to a repo that is not in `repos.toml` and has no
  remote that gives a name.
- `-32004` a note, task, plan, message, doc, `categories.toml` or `repos.toml` file could not be
  read, parsed or written.
- `-32005` a file kept changing on disk while loomd tried to write it, three times running.
  Retrying the request is safe.
- `-32006` already claimed: someone else holds the task's claim; the message names them.
- `-32007` plan not in progress: `task.claim` on a task of a plan that isn't `in_progress`,
  `plan.complete` on a plan that isn't, or `plan.expand` on a completed plan.
- `-32008` plan not complete: `plan.archive` on a plan that isn't `completed`.
- `-32009` plan has unfinished tasks: `plan.complete` while a task in the tree is open or doing.
- `-32010` already exists: `plan.add` with a taken slug, or `task.add` with a taken
  `(source, external_id)`, a link included, or a document in the way of `plan.add` or
  `plan.archive`.
- `-32011` plan not proposed: `plan.start` on a plan that isn't `proposed`.
- `-32012` task closed: `task.claim` on a done or dropped task.
- `-32013` archived: a write to an archived task or plan, or to a document of one.
- `-32015` plan revised: `plan.set` or `plan.expand` with a `revision` that is not the plan's
  current one. The message names the current revision, and `data` is `{revision}`; re-read the
  plan with `plan.get` and decide again.
- `-32014` blocked: `task.claim` without `force` on a task with an open blocker; the message names
  each one, its title and who holds it.
- `-32016` labels held: `labels.take` on a set another connection holds, when either wants it
  exclusively. The message names the first holder and says how many more there are.
- `-32017` not a receiver: this connection holds no labels, which messages and follows need, or a
  message it named did not reach the set it holds or was sent by it.
