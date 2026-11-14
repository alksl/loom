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

#[test]
fn inspect_leaves_unbuilt_subcommands_as_stubs() {
    for args in [&["reindex"][..], &["note", "list"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_loom"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("not built yet"),
            "{args:?}"
        );
    }
}
