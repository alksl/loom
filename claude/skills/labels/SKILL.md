---
name: labels
description: Use when this session's loom labels matter — finding out which labels it holds or who else holds a set, taking or releasing labels mid-session, starting a session with or without labels, or when a push or tool result says this session holds no loom labels or now holds them. Covers `LOOM_LABELS`, `labels_list`, `labels_take`, `labels_release`, sharing a set, what a set follows and missed, taking one exclusively, and what to do about a refusal. Trigger on "loom labels", "which labels", "who holds".
---

# A session's loom labels

A session can hold one set of `key=value` labels, such as `colour=green fruit=pear`, that it is
addressed by. Loom compares labels and never interprets them. What a label means, and which session
should hold it, comes from the user or your instructions, so take or release labels only when one of
those asks you to.

## Finding yours

A session started with `LOOM_LABELS` set takes those labels by itself, and takes them again whenever
loom reconnects. The loom instructions at the start of the session name the labels it asked for,
which is not proof that it got them.

In `labels_list`, your entry is the one whose `by` is this session's name in the loom instructions.
When there is none, you hold no labels.

## Taking and releasing

- `labels_take {labels: ["colour=green", "fruit=pear"]}` replaces the whole set you hold, so name
  the labels you want to keep as well.
- `exclusive: true` asks that no other session hold the identical set. A set with one label more or
  less is a different set and never in the way.
- `labels_release` gives up the whole set.

A message that reaches a set goes to all the sessions holding it, as one receiver: when one of them
marks it read, it is read for the others too. Taking a set brings you its unread messages. The
`messages` skill covers the rest.

What you last took or released is what loom takes after a reconnect, in place of `LOOM_LABELS`.
Labels end with the session, and a new session starts from the variable again.

A `labels_take` that fails because loomd cannot be reached still counts: loom takes that set once it
reconnects, and tells you how that went. Call `labels_release` if you no longer want it.

## What a set follows

What you follow while you hold a set, with `tasks_follow` or `notes_follow`, is stored for the set
and not for you:

- Every session holding the identical set follows it too, and one's unfollow ends it for all.
- A later session that takes the set follows it from the start. It is told what that is once, and is
  pushed what happened while nobody held the set, after its unread messages. That is the newest 200
  changes, each cut to a line, with the time it happened in `at` among its attributes: read the
  task, plan or note before you act on one.
- Follow after you take labels. A follow from before that, or while you are refused, is yours alone
  and ends with the session.
- A set nobody holds for 30 days loses its follows, and a session that takes it later is not told.

## When you are refused

A take is refused while another session holds the identical set exclusively, or, when yours is
exclusive, holds it at all. You then hold **no labels**, not even the ones from before the take.

A refused `labels_take` fails with who is in the way. For the labels in `LOOM_LABELS`, loom goes on
trying for a few seconds, and then says so once, at the end of a push or in a second text block of a
tool result. The same line tells you when `LOOM_LABELS` is malformed or a cancelled call changed
your labels, and a later one when a reconnect got the labels back.

Loom tries again only after a reconnect, so the rest is yours:

- Tell the user who holds the set, unless your instructions say what to do.
- Never stop the other session to free it. Call `labels_take` again once it has ended or released
  the set, or without `exclusive` if sharing is fine and the other session's hold is not exclusive.

## Starting other sessions

`LOOM_LABELS` is an ordinary environment variable, so a session started from inside a labelled one
inherits it. The new session then shares your set, or is refused when either of you wants the set
exclusively. Sessions that hold the identical set are one receiver, so unless you want the new one
to stand beside you as the same receiver, start it without the labels:

```sh
env -u LOOM_LABELS claude
```

To give it labels of its own, set the variable for that command. The labels are separated by spaces,
and the bare word `exclusive` among them takes the set exclusively:

```sh
LOOM_LABELS='colour=blue exclusive' claude
```
