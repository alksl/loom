# loomd protocol

loomd speaks JSON-RPC 2.0 over a unix socket, one JSON object per line in each direction. nvim and
`loom mcp` are written against this file, so a change here is a change to both.

The socket is `$XDG_RUNTIME_DIR/loom/loomd.sock` unless loomd was started with `--socket` or
`LOOM_SOCKET`. A request without an `id` is a notification: loomd runs it and sends no response.
Responses on one connection come in request order. An event caused by a request reaches the
subscriber on that connection before the request's response does.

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

`anchor.type` is `range`, `file` or `message`, with the fields the plan's
[note file](.plans/2026-11-14-loom-v1.md#the-note-file) section gives each. A `range` without `rev`
is on the working tree. Timestamps are UTC RFC 3339 to the second.

**Entry** is a note as the index knows it, enough to open the file and jump to the anchor.
`path`, `start` and `end` are `null` when the anchor type has none:

```json
{"id": "01JCX…", "file": "/…/01JCX….md", "worktree": "/src/shop-feat", "path": "lib/cart.rb",
 "start": 39, "end": 40, "state": "ok", "status": "open"}
```

## Methods

Every `worktree` and `cwd` is resolved through symlinks before it is compared, so any spelling of
the path works.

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
- **`index.rebuild {}`** → `{indexed, skipped}`. Drops the index and reindexes every note file,
  returning how many it indexed and how many failed to parse. loomd logs each skipped file.
- **`subscribe {cwd?}`** → `null`. Starts sending this connection events for notes whose worktree
  contains `cwd`, or for every note when `cwd` is left out. Subscribing again replaces the filter,
  and the subscription ends with the connection.

reply, set_status and refresh rewrite only `status`, `replies` and `anchor`, and keep a body saved
in nvim while they wrote.

## Events

Events are JSON-RPC notifications. Each goes to every subscriber whose `cwd` is inside the note's
worktree, and to every subscriber without a `cwd`.

- **`note.added`**, params Note. Sent for `note.add`, and for a note file that appears in the vault
  from outside loomd.
- **`note.changed`**, params `{id, file, worktree}`, plus `"deleted": true` when the file is gone.
  Sent once for each write loomd makes (reply, set_status, refresh, rm) and for each save or delete
  made outside loomd, such as nvim writing the file. A client showing the note should reload it.

## Errors

The error object is `{code, message}`. The message is for people; clients branch on the code.

- `-32700` parse error: the line is not JSON. The response `id` is `null`.
- `-32600` invalid request: no `"jsonrpc": "2.0"` or no `method`.
- `-32601` method not found.
- `-32602` invalid params: a missing or mistyped field, such as an unknown `status`.
- `-32603` internal error: the index failed.
- `-32001` no note has that id.
- `-32002` more than one note file has that id; the message names every file.
- `-32003` git: the worktree is not a git worktree, or a `rev` does not resolve.
- `-32004` a note file could not be read, parsed or written.
- `-32005` a note file kept changing on disk while loomd tried to write it, three times running.
  Retrying the request is safe.
