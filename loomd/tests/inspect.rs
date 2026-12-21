use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const HEAD: &str = "---
id: 01JCXA7Q3M2V9KX4T8E6RZ0B1N
kind: review
created: 2026-11-14T10:02:00Z
repo: { remote: git@example.com:acme/shop.git, worktree: /src/shop-feat, branch: feat }
";

const RANGE: &str = "anchor:
  type: range
  path: lib/cart.rb
  start: 39
  end: 40
  state: ok
  snippet: |
    items.sum(&:price)
";

const FILE: &str = "anchor: { type: file, path: lib/cart.rb, rev: 4f2a9c1, state: drifted }\n";

const MESSAGE: &str = "anchor:
  type: message
  rev: 4f2a9c1
  subject: Apply discounts before tax
  state: orphaned
  snippet: before tax
";

const TAIL: &str = "status: open
replies:
  - { author: claude, at: 2026-11-14T10:20:00Z, body: Staged a fixup }
---
This drops the discount when the cart is empty.
";

fn write_note(dir: &Path, name: &str, anchor: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("{HEAD}{anchor}{TAIL}")).unwrap();
    path
}

fn inspect(paths: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loom"))
        .args(["note", "inspect"])
        .args(paths)
        .output()
        .unwrap()
}

fn documents(stdout: &[u8]) -> Vec<Value> {
    serde_json::Deserializer::from_slice(stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn inspect_prints_a_note_of_each_anchor_type_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let range = write_note(dir.path(), "range.md", RANGE);
    let file = write_note(dir.path(), "file.md", FILE);
    let message = write_note(dir.path(), "message.md", MESSAGE);

    let out = inspect(&[&range, &file, &message]);

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let notes = documents(&out.stdout);
    assert_eq!(notes.len(), 3);
    assert_eq!(
        notes[0],
        serde_json::json!({
            "id": "01JCXA7Q3M2V9KX4T8E6RZ0B1N",
            "kind": "review",
            "created": "2026-11-14T10:02:00Z",
            "repo": {
                "remote": "git@example.com:acme/shop.git",
                "worktree": "/src/shop-feat",
                "branch": "feat",
            },
            "anchor": {
                "type": "range",
                "path": "lib/cart.rb",
                "start": 39,
                "end": 40,
                "state": "ok",
                "snippet": "items.sum(&:price)\n",
            },
            "status": "open",
            "replies": [
                { "author": "claude", "at": "2026-11-14T10:20:00Z", "body": "Staged a fixup" },
            ],
            "body": "This drops the discount when the cart is empty.\n",
        })
    );
    assert_eq!(
        notes[1]["anchor"],
        serde_json::json!({
            "type": "file",
            "path": "lib/cart.rb",
            "rev": "4f2a9c1",
            "state": "drifted",
        })
    );
    assert_eq!(
        notes[2]["anchor"],
        serde_json::json!({
            "type": "message",
            "rev": "4f2a9c1",
            "subject": "Apply discounts before tax",
            "state": "orphaned",
            "snippet": "before tax",
        })
    );
}

#[test]
fn inspect_reports_an_invalid_file_on_stderr_and_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.md");
    std::fs::write(&bad, "no frontmatter here\n").unwrap();

    let out = inspect(&[&bad]);

    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.starts_with(&format!("{}: ", bad.display())),
        "stderr: {stderr}"
    );
}

#[test]
fn inspect_carries_on_past_a_bad_file_then_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let range = write_note(dir.path(), "range.md", RANGE);
    let bad = dir.path().join("bad.md");
    std::fs::write(&bad, format!("{HEAD}status: open\n---\nno anchor\n")).unwrap();
    let message = write_note(dir.path(), "message.md", MESSAGE);

    let out = inspect(&[&range, &bad, &message]);

    assert_eq!(out.status.code(), Some(1));
    let notes = documents(&out.stdout);
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0]["anchor"]["type"], "range");
    assert_eq!(notes[1]["anchor"]["type"], "message");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 1, "stderr: {stderr}");
    assert!(
        stderr.starts_with(&format!("{}: ", bad.display())),
        "stderr: {stderr}"
    );
}

const TASK: &str = r#"---
id: 01JD2F8K6T3W9Q4N7B5X0C1M2P
created: 2026-11-15T09:12:00Z
title: "Review requested: acme/shop#412"
status: doing
source: github
external_id: "9876543210"
url: https://example.com/acme/shop/pull/412
upstream: open
repo: acme/shop
worktree: null
category: review
triage: { by: model, confidence: 0.8 }
tags: [review_requested]
priority: high
plan: loom-tasks
parent: null
blocked_by: [01JD2G]
claimed_by: claude-01JD2K@/src/shop
claimed_at: 2026-11-15T10:00:00Z
locked: [status]
replies:
  - { author: claude, at: 2026-11-15T10:20:00Z, body: On it }
---
Someone asked for a review.
"#;

const PLAN: &str = r#"---
slug: loom-tasks
created: 2026-11-15T09:00:00Z
title: "loom v2: tasks, plans and triage"
status: in_progress
repos: [acme/shop]
doc: /src/shop/docs/tasks.md
replies: []
---
The overview.
"#;

fn inspect_kind(kind: &str, paths: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loom"))
        .args([kind, "inspect"])
        .args(paths)
        .output()
        .unwrap()
}

#[test]
fn task_inspect_prints_every_field_of_a_task_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("task.md");
    std::fs::write(&path, TASK).unwrap();

    let out = inspect_kind("task", &[&path]);

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        documents(&out.stdout),
        [serde_json::json!({
            "id": "01JD2F8K6T3W9Q4N7B5X0C1M2P",
            "created": "2026-11-15T09:12:00Z",
            "title": "Review requested: acme/shop#412",
            "status": "doing",
            "source": "github",
            "external_id": "9876543210",
            "key": null,
            "links": [],
            "url": "https://example.com/acme/shop/pull/412",
            "upstream": "open",
            "repo": "acme/shop",
            "worktree": null,
            "category": "review",
            "triage": {"by": "model", "confidence": 0.8},
            "tags": ["review_requested"],
            "priority": "high",
            "plan": "loom-tasks",
            "parent": null,
            "blocked_by": ["01JD2G"],
            "claimed_by": "claude-01JD2K@/src/shop",
            "claimed_at": "2026-11-15T10:00:00Z",
            "locked": ["status"],
            "request": null,
            "comments": [],
            "replies": [{"author": "claude", "at": "2026-11-15T10:20:00Z", "body": "On it"}],
            "body": "Someone asked for a review.\n",
        })]
    );
}

#[test]
fn plan_inspect_prints_every_field_of_a_plan_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plan.md");
    std::fs::write(&path, PLAN).unwrap();

    let out = inspect_kind("plan", &[&path]);

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        documents(&out.stdout),
        [serde_json::json!({
            "slug": "loom-tasks",
            "created": "2026-11-15T09:00:00Z",
            "title": "loom v2: tasks, plans and triage",
            "status": "in_progress",
            "repos": ["acme/shop"],
            "doc": "/src/shop/docs/tasks.md",
            "revision": 0,
            "goal": null,
            "comments": [],
            "replies": [],
            "body": "The overview.\n",
        })]
    );
}

#[test]
fn task_and_plan_inspect_carry_on_past_a_bad_file_then_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let task = dir.path().join("task.md");
    std::fs::write(&task, TASK).unwrap();
    let plan = dir.path().join("plan.md");
    std::fs::write(&plan, PLAN).unwrap();
    let bad = dir.path().join("bad.md");
    std::fs::write(&bad, "---\nstatus: nonsense\n---\n").unwrap();

    for (kind, good, key) in [("task", &task, "id"), ("plan", &plan, "slug")] {
        let out = inspect_kind(kind, &[good, &bad, good]);

        assert_eq!(out.status.code(), Some(1), "{kind}");
        let parsed = documents(&out.stdout);
        assert_eq!(parsed.len(), 2, "{kind}");
        assert!(parsed.iter().all(|doc| doc[key].is_string()), "{kind}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 1, "{kind} stderr: {stderr}");
        assert!(
            stderr.starts_with(&format!("{}: ", bad.display())),
            "{kind} stderr: {stderr}"
        );
    }
}
