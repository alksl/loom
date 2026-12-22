//! What a label set missed while no session held it, as a file `follows/<ulid>.jsonl` beside the
//! set's own: one change a line, oldest first, and a count of those too old to keep.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::follow::flat;
use crate::note;
use crate::push::Push;

/// The most changes kept for a set.
const MOST: usize = 200;
/// The lines after which the file is written anew with only what is still kept.
const LINES_MOST: usize = 2 * MOST;
/// The most characters of a push that are kept.
const LINE_MAX: usize = 300;

/// A push nobody was there for, as one line of text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub id: String,
    pub at: String,
    pub content: String,
    pub meta: Value,
}

impl Change {
    pub fn new(id: String, at: String, push: &Push) -> Change {
        let whole = flat(push.content.trim(), usize::MAX);
        let mut content = flat(&whole, LINE_MAX);
        if content != whole {
            let read = match push.meta["kind"].as_str() {
                Some("plan") => "plan_get",
                Some("task") => "task_get",
                _ => "note_get",
            };
            content += &format!(" Read the rest with {read}.");
        }
        Change {
            id,
            at,
            content,
            meta: push.meta.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Change(Change),
    Dropped { dropped: u64 },
}

/// The changes in one file, in memory as they are on disk.
pub struct Kept {
    file: PathBuf,
    changes: VecDeque<Change>,
    /// How many changes were not kept or are no longer.
    dropped: u64,
    /// Those of `dropped` that the file does not tell of, since it could not be written.
    unwritten: u64,
    lines: usize,
    /// Whether the file may end in part of a line.
    torn: bool,
}

impl Kept {
    /// Nothing kept yet, for a `file` that is not there.
    pub fn new(file: PathBuf) -> Kept {
        Kept {
            file,
            changes: VecDeque::new(),
            dropped: 0,
            unwritten: 0,
            lines: 0,
            torn: false,
        }
    }

    /// Reads `file`, where none is there when nothing is kept. A line that does not parse, as the
    /// last one may not after a crash, is skipped.
    pub fn read(file: PathBuf) -> io::Result<Kept> {
        let bytes = match std::fs::read(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            read => read?,
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut kept = Kept {
            lines: text.lines().count(),
            torn: !text.is_empty() && !text.ends_with('\n'),
            ..Kept::new(file)
        };
        for line in text.lines() {
            match serde_json::from_str(line) {
                Ok(Line::Change(change)) => kept.push(change),
                Ok(Line::Dropped { dropped }) => kept.dropped += dropped,
                Err(_) => {}
            }
        }
        Ok(kept)
    }

    /// Adds `changes` with one write, which is not synced: a crash of the machine may lose the last
    /// ones. When it fails they count as dropped.
    pub fn keep(&mut self, changes: Vec<Change>) -> note::Result<()> {
        let mut text = String::new();
        if self.torn {
            text.push('\n');
        }
        if self.unwritten > 0 {
            let dropped = self.unwritten;
            text += &line(&Line::Dropped { dropped });
        }
        for change in &changes {
            text += &line(change);
        }
        if let Err(e) = append(&self.file, &text) {
            self.torn = true;
            self.dropped += changes.len() as u64;
            self.unwritten += changes.len() as u64;
            return Err(e.into());
        }
        self.torn = false;
        self.unwritten = 0;
        self.lines += text.lines().count();
        for change in changes {
            self.push(change);
        }
        if self.lines > LINES_MOST {
            self.rewrite()?;
        }
        Ok(())
    }

    /// Takes out the changes with `ids`, and `dropped` from the count of those that were not kept.
    pub fn forget(&mut self, ids: &[String], dropped: u64) -> note::Result<()> {
        self.changes.retain(|change| !ids.contains(&change.id));
        self.dropped = self.dropped.saturating_sub(dropped);
        if self.is_empty() {
            *self = Kept::new(self.file.clone());
            return match std::fs::remove_file(&self.file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        self.rewrite()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.dropped == 0
    }

    /// The changes, oldest first, and how many more there were, as a client is told.
    pub fn told(&self) -> Value {
        json!({"dropped": self.dropped, "changes": self.changes})
    }

    fn push(&mut self, change: Change) {
        self.changes.push_back(change);
        if self.changes.len() > MOST {
            self.changes.pop_front();
            self.dropped += 1;
        }
    }

    /// Writes the file anew with only what is kept.
    fn rewrite(&mut self) -> note::Result<()> {
        let mut text = String::new();
        if self.dropped > 0 {
            let dropped = self.dropped;
            text += &line(&Line::Dropped { dropped });
        }
        for change in &self.changes {
            text += &line(change);
        }
        note::replace_file(&self.file, &text)?;
        self.lines = text.lines().count();
        self.unwritten = 0;
        self.torn = false;
        Ok(())
    }
}

fn line(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("a line serializes") + "\n"
}

fn append(file: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(file)?;
    file.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(n: usize) -> Change {
        Change {
            id: n.to_string(),
            at: "2026-12-22T09:00:00Z".to_owned(),
            content: format!("Change {n}"),
            meta: json!({}),
        }
    }

    fn ids(kept: &Kept) -> Vec<&str> {
        kept.changes.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn kept_is_the_newest_200_and_how_many_were_dropped_also_once_written_anew() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jsonl");
        let mut kept = Kept::read(file.clone()).unwrap();

        for n in 0..450 {
            kept.keep(vec![change(n)]).unwrap();
        }
        let read = Kept::read(file.clone()).unwrap();

        let newest: Vec<String> = (250..450).map(|n| n.to_string()).collect();
        for kept in [&kept, &read] {
            assert_eq!(ids(kept), newest);
            assert_eq!(kept.dropped, 250);
        }
        let lines = std::fs::read_to_string(file).unwrap().lines().count();
        assert!(lines <= LINES_MOST, "{lines}");
    }

    #[test]
    fn kept_skips_a_torn_last_line_and_goes_on_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jsonl");
        let whole = line(&change(1));
        std::fs::write(&file, format!("{whole}{{\"id\":\"2\",\"cont")).unwrap();

        let mut kept = Kept::read(file.clone()).unwrap();
        kept.keep(vec![change(3)]).unwrap();
        let read = Kept::read(file).unwrap();

        assert_eq!(ids(&kept), ["1", "3"]);
        assert_eq!(ids(&read), ["1", "3"]);
    }

    #[test]
    fn kept_counts_what_it_could_not_write_and_says_so_with_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jsonl");
        let mut kept = Kept::read(file.clone()).unwrap();

        std::fs::create_dir(&file).unwrap();
        let failed = kept.keep(vec![change(1), change(2)]);
        std::fs::remove_dir(&file).unwrap();
        kept.keep(vec![change(3)]).unwrap();
        let read = Kept::read(file).unwrap();

        assert!(failed.is_err());
        assert_eq!(ids(&read), ["3"]);
        assert_eq!(read.dropped, 2);
        assert_eq!(kept.dropped, 2);
    }

    #[test]
    fn kept_change_is_one_line_and_names_the_tool_for_the_rest_when_cut() {
        let push = |content: &str, meta| Push {
            content: content.to_owned(),
            meta,
        };
        let new = |push| Change::new("1".to_owned(), "now".to_owned(), &push).content;

        let short = new(push("Task 1\n\nis done.\n", json!({"kind": "task"})));
        let note = new(push(&"é".repeat(400), json!({"id": "1"})));

        assert_eq!(short, "Task 1 is done.");
        assert_eq!(
            note,
            format!("{}… Read the rest with note_get.", "é".repeat(300))
        );
    }
}
