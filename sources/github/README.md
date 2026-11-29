# GitHub notifications source

`loom-github` turns each GitHub notification thread in the owners you allow into a loom task,
and moves the task to `done` when its pull request merges or closes or its issue closes. It is a
short bash script around `gh api`, with its jq programs in the `.jq` files beside it, and a
placeholder until the real source is settled. It only reads from GitHub, as whatever account
`gh auth status` shows.

Each run fetches the unread threads updated since the last successful run, and saves the new time
only when every upsert succeeds, so a failed run is retried in full. A thread you read on
github.com before the next run never reaches loom, so for a first import of what you have already
read, run once with `--full`.

## Upstream

Each task's `upstream` comes from the thread's pull request or issue, fetched once per thread from
its subject URL (the pulls endpoint for a pull request):

| subject                      | `upstream`                       |
| ---------------------------- | -------------------------------- |
| pull request, `merged: true` | `merged`                         |
| other closed pull request    | `closed`                         |
| open pull request, `draft`   | `draft`                          |
| other open pull request      | `open`                           |
| issue                        | `open` or `closed`, from `state` |

The rules are in [`subject.jq`](subject.jq). A task already in the vault takes the new value at
the next run that sees its thread again; `--full` revisits every thread of the last 7 days.

## Triage rules

A rule sets `category` only where the notification alone settles it; every other thread is left for
the next triage layer. Rules are the `rules` list in [`thread.jq`](thread.jq), and
[`categories.toml`](categories.toml) is an example vault file naming each category they emit.

| `reason`           | subject type | category   |
| ------------------ | ------------ | ---------- |
| `review_requested` | PullRequest  | `review`   |
| `ci_activity`      | any          | `ci`       |
| `security_alert`   | any          | `security` |
| `assign`           | any          | `assigned` |
| anything else      |              | none       |

## Configuration

- `LOOM_GITHUB_ORGS`, required: the organisations or users whose notifications become tasks,
  separated by spaces or commas, such as `acme acme-labs`. A thread in any other owner's repository
  is dropped before its pull request or issue is fetched. GitHub still lists every notification,
  since it can't filter them by owner. After adding an owner, run once with `--full` to pick up
  its recent threads.
- `LOOM_GITHUB_STATE`: where the saved time lives. Default `$XDG_STATE_HOME/loom/github.json`, or
  `~/.local/state/loom/github.json`.
- `--full[=<days>d]`: a one-off import of the last 7 days, or `<days>`, read or not, ignoring the
  saved time. It also picks up threads you marked Done on github.com, which the API returns as
  read.
- `--dry-run`: print each `task.upsert` params object as a JSON line instead of calling `loom`, and
  save nothing.
- `GH_HOST`, `GH_TOKEN` and the rest of `gh`'s environment pass through to `gh`; `LOOM_SOCKET`
  passes through to `loom`.

## Running it

By hand, from the repo root:

```sh
export LOOM_GITHUB_ORGS="acme acme-labs"
sources/github/loom-github --dry-run   # see what it would send
sources/github/loom-github             # upsert, and save the time
sources/github/smoke-test              # run it against the fixtures with stub gh and loom
```

With the timer, every 15 minutes: copy [`github.env.example`](github.env.example) to
`github.env` beside it, which git ignores, set `LOOM_GITHUB_ORGS`, and run `mise run install` from
the repo root. Besides the rest of loom, that does this:

```sh
install -Dm 755 -t ~/.local/lib/loom-github sources/github/loom-github
install -Dm 644 -t ~/.local/lib/loom-github sources/github/*.jq
ln -sf ~/.local/lib/loom-github/loom-github ~/.local/bin/loom-github
install -Dm 600 sources/github/github.env ~/.config/loom/github.env
cp sources/github/loom-github.service sources/github/loom-github.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now loom-github.timer
```

`journalctl --user -u loom-github.service` shows each run's summary and warnings. The service reads
its environment from `~/.config/loom/github.env`, and each run picks up edits to it, but the next
install replaces it with the checkout's `github.env`, so edit that one. Add `GH_TOKEN` there too if
`gh` keeps its token in a keyring the user manager can't reach.
