//! A task file, `tasks/<id>.md`: YAML frontmatter between `---` lines, then a markdown body.
//!
//! PROTOCOL.md's "The task file" says who writes each field. A source writes through an upsert,
//! and [`Upsert::create`] and [`Upsert::apply`] are its rules as pure functions over the parsed
//! file. [`update`] writes the result back, splicing only the fields that changed.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::categories::Categories;
use crate::note::{self, Reply};

pub use crate::note::{Error, Result};

/// Serializes as the frontmatter fields with `body` alongside them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Task {
    #[serde(flatten)]
    pub meta: Frontmatter,
    pub body: String,
}

/// A missing nullable field reads as `null` and a missing list as `[]`, so a hand-written file
/// needs only `id`, `created`, `title` and `status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frontmatter {
    pub id: String,
    pub created: String,
    pub title: String,
    pub status: Status,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub external_id: Option<String>,
    /// The upstream item's canonical id, which joins the upserts of several sources into one task.
    #[serde(default)]
    pub key: Option<String>,
    /// The other sources' `(source, external_id)` pairs that joined this task by `key`.
    #[serde(default)]
    pub links: Vec<Link>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub upstream: Option<Upstream>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub triage: Option<Triage>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub claimed_by: Option<String>,
    #[serde(default)]
    pub claimed_at: Option<String>,
    #[serde(default)]
    pub locked: Vec<Lockable>,
    /// What someone asked a session to do with the task, until `task.set` clears it.
    #[serde(default)]
    pub request: Option<Request>,
    /// Comments on lines of the task's documents, until a session clears each.
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default)]
    pub replies: Vec<Reply>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub by: String,
    pub at: String,
    #[serde(default)]
    pub body: String,
}

/// A comment on lines `start..=end` (1-based) of a document of a task or plan. As on a note's
/// anchor, the snippet is authoritative and the range is a hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    /// The document's name, left out for one on the research.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    pub by: String,
    pub at: String,
    pub body: String,
    pub start: u32,
    pub end: u32,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Open,
    Doing,
    Done,
    Dropped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub source: String,
    pub external_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Upstream {
    Open,
    Draft,
    Merged,
    Closed,
}

impl Upstream {
    /// The status an upstream value moves a task to: `done` once the item is merged or closed.
    pub fn status(self) -> Status {
        match self {
            Upstream::Open | Upstream::Draft => Status::Open,
            Upstream::Merged | Upstream::Closed => Status::Done,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Triage {
    pub by: TriageBy,
    /// From 0 to 1, or `None` for certain. Only the local model sets one.
    #[serde(default)]
    pub confidence: Option<f64>,
}

impl Triage {
    /// What an upsert writes with the category it sets.
    pub const RULE: Triage = Triage {
        by: TriageBy::Rule,
        confidence: None,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TriageBy {
    Rule,
    Model,
    Claude,
    Person,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

/// A field a person or agent has set, which upserts leave alone from then on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lockable {
    Status,
    Category,
}

impl Task {
    pub fn parse(text: &str) -> Result<Task> {
        let (meta, body) = note::parse_file(text)?;
        Ok(Task { meta, body })
    }

    pub fn render(&self) -> Result<String> {
        note::render_file(&self.meta, &self.body)
    }

    pub fn read(path: &Path) -> Result<Task> {
        Task::parse(&std::fs::read_to_string(path)?)
    }

    pub fn is_locked(&self, field: Lockable) -> bool {
        self.meta.locked.contains(&field)
    }

    /// Every `(source, external_id)` that points at this task: its creator's, then its links.
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        let creator = self
            .meta
            .source
            .as_deref()
            .zip(self.meta.external_id.as_deref());
        creator.into_iter().chain(
            self.meta
                .links
                .iter()
                .map(|link| (link.source.as_str(), link.external_id.as_str())),
        )
    }
}

/// Writes a whole task, replacing any file at `path`.
pub fn write(path: &Path, task: &Task) -> Result<()> {
    note::write_file(path, &task.meta, &task.body)
}

/// A task as [`update`] wrote it, and the names of the fields that changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Updated {
    pub task: Task,
    pub changed: Vec<String>,
}

/// Rewrites the task at `path` to what `edit` makes of it as it is on disk now. Only the fields
/// whose value changed are spliced in; the body and every other field stay byte-for-byte. A
/// change to nothing writes nothing.
pub fn update(path: &Path, mut edit: impl FnMut(&Task) -> Task) -> Result<Updated> {
    let changes = note::write_changes(
        path,
        |meta: &Frontmatter, body: &str| {
            let task = edit(&Task {
                meta: meta.clone(),
                body: body.to_owned(),
            });
            (task.meta, task.body)
        },
        || {},
    )?;
    Ok(Updated {
        task: Task {
            meta: changes.meta,
            body: changes.body,
        },
        changed: changes.changed,
    })
}

/// The params of `task.upsert`: a source's view of one item.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Upsert {
    pub source: String,
    pub external_id: String,
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    /// `None` when the key is left out, `Some(None)` when it is `null`.
    #[serde(default, deserialize_with = "present")]
    pub url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub upstream: Option<Option<Upstream>>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub priority: Option<Priority>,
}

/// Reads a key that is present, `null` included, as `Some`, so a left-out key stays `None`.
pub(crate) fn present<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

impl Upsert {
    /// The task an upsert creates when no task has its `(source, external_id)`.
    pub fn create(&self, id: &str, created: &str) -> Task {
        Task {
            meta: Frontmatter {
                id: id.to_owned(),
                created: created.to_owned(),
                title: self.title.clone(),
                status: self
                    .upstream
                    .flatten()
                    .map_or(Status::Open, Upstream::status),
                source: Some(self.source.clone()),
                external_id: Some(self.external_id.clone()),
                key: self.key.clone(),
                links: vec![],
                url: self.url.clone().flatten(),
                upstream: self.upstream.flatten(),
                repo: self.repo.clone(),
                worktree: self.worktree.clone(),
                category: self.category.clone(),
                triage: self.category.as_ref().map(|_| Triage::RULE),
                tags: self.tags.clone(),
                priority: self.priority.unwrap_or_default(),
                plan: None,
                parent: None,
                blocked_by: vec![],
                claimed_by: None,
                claimed_at: None,
                locked: vec![],
                request: None,
                comments: vec![],
                replies: vec![],
            },
            body: self.body.clone().unwrap_or_default(),
        }
    }

    /// The task an upsert leaves behind on an existing task.
    ///
    /// It rewrites `title`, and `url` and `upstream` when given (`null` clears them), moves
    /// `status` when `upstream` crosses between open and done while `status` is not locked, adds
    /// `tags`, and fills an empty `category` as a rule. A pair the task does not know yet joins its
    /// `links`, and a `key` fills an empty one.
    pub fn apply(&self, task: &Task) -> Task {
        let mut task = task.clone();
        let pair = (self.source.as_str(), self.external_id.as_str());
        if !task.pairs().any(|known| known == pair) {
            task.meta.links.push(Link {
                source: self.source.clone(),
                external_id: self.external_id.clone(),
            });
        }
        let meta = &mut task.meta;
        if meta.key.is_none() {
            meta.key = self.key.clone();
        }
        meta.title = self.title.clone();
        if let Some(url) = &self.url {
            meta.url = url.clone();
        }
        if let Some(upstream) = self.upstream {
            let side = upstream.map(Upstream::status);
            if let Some(status) = side
                && side != meta.upstream.map(Upstream::status)
                && !meta.locked.contains(&Lockable::Status)
            {
                meta.status = status;
            }
            meta.upstream = upstream;
        }
        for tag in &self.tags {
            if !meta.tags.contains(tag) {
                meta.tags.push(tag.clone());
            }
        }
        if let Some(category) = &self.category
            && meta.category.is_none()
            && !meta.locked.contains(&Lockable::Category)
        {
            meta.category = Some(category.clone());
            meta.triage = Some(Triage::RULE);
        }
        task
    }
}

/// Whether `task` needs triage against `categories` as they are now.
///
/// A task with a category but no `triage` is taken as certain, and when the file defines no
/// categories any name counts as one.
pub fn needs_triage(task: &Frontmatter, categories: &Categories) -> bool {
    let Some(category) = &task.category else {
        return true;
    };
    let confidence = task.triage.and_then(|triage| triage.confidence);
    !categories.accepts(category)
        || confidence.is_some_and(|confidence| confidence < categories.triage.threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"---
id: 01JD2F8K6T3W9Q4N7B5X0C1M2P
created: 2026-11-15T09:12:00Z
title: "Review requested: acme/shop#412"
status: open             # open | doing | done | dropped
source: github
external_id: "9876543210"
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
replies: []
---
Someone asked for a review of the discount change.
"#;

    fn example() -> Task {
        Task::parse(EXAMPLE).unwrap()
    }

    fn upsert() -> Upsert {
        Upsert {
            source: "github".into(),
            external_id: "9876543210".into(),
            key: None,
            title: "Review requested: acme/shop#412".into(),
            url: Some(Some("https://example.com/acme/shop/pull/412".into())),
            upstream: Some(Some(Upstream::Open)),
            body: Some("Someone asked for a review of the discount change.\n".into()),
            repo: Some("acme/shop".into()),
            worktree: None,
            category: Some("review".into()),
            tags: vec!["review_requested".into()],
            priority: None,
        }
    }

    fn categories(toml: &str) -> Categories {
        Categories::parse(toml).unwrap()
    }

    #[test]
    fn task_parses_every_field_of_the_example() {
        let task = example();
        assert_eq!(
            task.meta,
            Frontmatter {
                id: "01JD2F8K6T3W9Q4N7B5X0C1M2P".into(),
                created: "2026-11-15T09:12:00Z".into(),
                title: "Review requested: acme/shop#412".into(),
                status: Status::Open,
                source: Some("github".into()),
                external_id: Some("9876543210".into()),
                key: None,
                links: vec![],
                url: Some("https://example.com/acme/shop/pull/412".into()),
                upstream: Some(Upstream::Open),
                repo: Some("acme/shop".into()),
                worktree: None,
                category: Some("review".into()),
                triage: Some(Triage {
                    by: TriageBy::Rule,
                    confidence: None,
                }),
                tags: vec!["review_requested".into()],
                priority: Priority::Normal,
                plan: None,
                parent: None,
                blocked_by: vec![],
                claimed_by: None,
                claimed_at: None,
                locked: vec![],
                request: None,
                comments: vec![],
                replies: vec![],
            }
        );
        assert_eq!(
            task.body,
            "Someone asked for a review of the discount change.\n"
        );
    }

    #[test]
    fn task_round_trips_every_field_set() {
        let mut task = example();
        task.meta.status = Status::Doing;
        task.meta.upstream = Some(Upstream::Closed);
        task.meta.worktree = Some("/src/shop-feat".into());
        task.meta.triage = Some(Triage {
            by: TriageBy::Model,
            confidence: Some(0.42),
        });
        task.meta.priority = Priority::Urgent;
        task.meta.plan = Some("loom-tasks".into());
        task.meta.parent = Some("01JD2G".into());
        task.meta.blocked_by = vec!["01JD2H".into(), "01JD2J".into()];
        task.meta.claimed_by = Some("claude-01JD2K@/src/shop-feat".into());
        task.meta.claimed_at = Some("2026-11-15T10:00:00Z".into());
        task.meta.locked = vec![Lockable::Status, Lockable::Category];
        task.meta.request = Some(Request {
            by: "anton".into(),
            at: "2026-11-15T10:10:00Z".into(),
            body: "Why does this fail?\n\nOnly on CI.".into(),
        });
        task.meta.replies = vec![Reply {
            author: "claude".into(),
            at: "2026-11-15T10:20:00Z".into(),
            body: "Staged a fixup.".into(),
        }];

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task.md");
        write(&path, &task).unwrap();

        assert_eq!(Task::read(&path).unwrap(), task);
    }

    #[test]
    fn task_without_optional_fields_reads_them_as_null_and_empty() {
        let task =
            Task::parse("---\nid: x\ncreated: 2026-11-15T09:12:00Z\ntitle: t\nstatus: done\n---\n")
                .unwrap();
        assert_eq!(task.meta.source, None);
        assert_eq!(task.meta.triage, None);
        assert_eq!(task.meta.priority, Priority::Normal);
        assert!(task.meta.tags.is_empty() && task.meta.locked.is_empty());
        assert!(task.meta.replies.is_empty());
        assert_eq!(task.body, "");
    }

    #[test]
    fn task_rejects_values_outside_the_contract() {
        for (field, bad) in [
            ("status: open", "status: blocked"),
            ("upstream: open", "upstream: abandoned"),
            ("priority: normal", "priority: p1"),
            ("triage: { by: rule", "triage: { by: robot"),
            ("locked: []", "locked: [title]"),
        ] {
            let text = EXAMPLE.replacen(field, bad, 1);
            assert!(
                matches!(Task::parse(&text), Err(Error::Yaml(_))),
                "accepted {bad}"
            );
        }
        assert!(matches!(
            Task::parse("no frontmatter\n"),
            Err(Error::NoFrontmatter)
        ));
    }

    #[test]
    fn task_update_splices_only_the_changed_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task.md");
        let edited_body = "Hand-edited.\n\n---\n\nstatus: done is prose here.\n";
        let on_disk = EXAMPLE.replace(
            "Someone asked for a review of the discount change.\n",
            edited_body,
        );
        std::fs::write(&path, &on_disk).unwrap();

        let updated = update(&path, |task| {
            let mut task = task.clone();
            task.meta.status = Status::Done;
            task.meta.tags.push("merged".into());
            task
        })
        .unwrap();

        assert_eq!(updated.changed, ["status", "tags"]);
        let text = std::fs::read_to_string(&path).unwrap();
        let expected = on_disk
            .replace(
                "status: open             # open | doing | done | dropped\n",
                "status: done\n",
            )
            .replace(
                "tags: [review_requested]\n",
                "tags:\n- review_requested\n- merged\n",
            );
        assert_eq!(text, expected);
        assert_eq!(Task::read(&path).unwrap(), updated.task);
    }

    #[test]
    fn task_update_writes_the_body_when_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task.md");
        std::fs::write(&path, EXAMPLE).unwrap();

        let updated = update(&path, |task| Task {
            meta: task.meta.clone(),
            body: "New body.\n".into(),
        })
        .unwrap();

        assert_eq!(updated.changed, ["body"]);
        let (frontmatter, _) = EXAMPLE.rsplit_once("---\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{frontmatter}---\nNew body.\n")
        );
    }

    #[test]
    fn task_update_that_changes_nothing_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task.md");
        std::fs::write(&path, EXAMPLE).unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();

        let updated = update(&path, |task| upsert().apply(task)).unwrap();

        assert!(updated.changed.is_empty(), "{:?}", updated.changed);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), EXAMPLE);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
    }

    #[test]
    fn task_update_reapplies_its_edit_to_a_save_that_lands_mid_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task.md");
        std::fs::write(&path, EXAMPLE).unwrap();
        let saved = EXAMPLE.replace("locked: []", "locked: [status]");
        let mut saves = 0;
        let mut edits = 0;

        let mut closed = upsert();
        closed.upstream = Some(Some(Upstream::Closed));
        let changes = note::write_changes(
            &path,
            |meta: &Frontmatter, body: &str| {
                edits += 1;
                let task = closed.apply(&Task {
                    meta: meta.clone(),
                    body: body.to_owned(),
                });
                (task.meta, task.body)
            },
            || {
                if saves == 0 {
                    std::fs::write(&path, &saved).unwrap();
                    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
                    std::fs::File::options()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(later)
                        .unwrap();
                }
                saves += 1;
            },
        )
        .unwrap();

        assert_eq!(edits, 2);
        assert_eq!(changes.changed, ["upstream"]);
        let reread = Task::read(&path).unwrap();
        assert_eq!(reread.meta.status, Status::Open, "the hand lock was lost");
        assert_eq!(reread.meta.upstream, Some(Upstream::Closed));
        assert_eq!(reread.meta.locked, [Lockable::Status]);
    }

    #[test]
    fn upsert_creates_a_task_from_every_field_given() {
        let mut upsert = upsert();
        upsert.priority = Some(Priority::High);
        let task = upsert.create("01JD2F8K6T3W9Q4N7B5X0C1M2P", "2026-11-15T09:12:00Z");

        let mut expected = example();
        expected.meta.priority = Priority::High;
        assert_eq!(task, expected);
    }

    #[test]
    fn upsert_creates_open_or_done_from_upstream_and_no_triage_without_a_category() {
        for (upstream, status) in [
            (None, Status::Open),
            (Some(Upstream::Open), Status::Open),
            (Some(Upstream::Draft), Status::Open),
            (Some(Upstream::Merged), Status::Done),
            (Some(Upstream::Closed), Status::Done),
        ] {
            let mut upsert = upsert();
            upsert.upstream = Some(upstream);
            upsert.category = None;
            upsert.body = None;
            let task = upsert.create("id", "now").meta;
            assert_eq!(task.status, status);
            assert_eq!(task.category, None);
            assert_eq!(task.triage, None);
        }
        let task = upsert().create("id", "now");
        assert_eq!(
            task.body,
            "Someone asked for a review of the discount change.\n"
        );
        let mut bodiless = upsert();
        bodiless.body = None;
        assert_eq!(bodiless.create("id", "now").body, "");
    }

    #[test]
    fn upsert_rewrites_title_url_and_upstream_and_adds_tags() {
        let mut upsert = upsert();
        upsert.title = "Review requested again: acme/shop#412".into();
        upsert.url = Some(Some("https://example.com/acme/shop/pull/412#new".into()));
        upsert.tags = vec!["mentioned".into(), "review_requested".into()];

        let task = upsert.apply(&example()).meta;

        assert_eq!(task.title, "Review requested again: acme/shop#412");
        assert_eq!(
            task.url.as_deref(),
            Some("https://example.com/acme/shop/pull/412#new")
        );
        assert_eq!(task.tags, ["review_requested", "mentioned"]);
    }

    #[test]
    fn upsert_never_removes_a_tag() {
        let mut upsert = upsert();
        upsert.tags.clear();
        assert_eq!(upsert.apply(&example()).meta.tags, ["review_requested"]);
    }

    #[test]
    fn upsert_never_rewrites_body_priority_repo_worktree_claim_request_or_comments() {
        let mut existing = example();
        existing.body = "Edited by hand.\n".into();
        existing.meta.priority = Priority::Urgent;
        existing.meta.repo = Some("acme/other".into());
        existing.meta.worktree = Some("/src/other".into());
        existing.meta.claimed_by = Some("claude-1@/src/other".into());
        existing.meta.claimed_at = Some("2026-11-15T10:00:00Z".into());
        existing.meta.request = Some(Request {
            by: "anton".into(),
            at: "2026-11-15T10:10:00Z".into(),
            body: String::new(),
        });
        existing.meta.comments = vec![Comment {
            document: None,
            id: "01JD2L".into(),
            by: "person".into(),
            at: "2026-11-15T10:30:00Z".into(),
            body: "Which cart?".into(),
            start: 5,
            end: 5,
            snippet: "In the cart.\n".into(),
        }];

        let mut upsert = upsert();
        upsert.body = Some("From the source.\n".into());
        upsert.priority = Some(Priority::Low);
        upsert.worktree = Some("/src/shop".into());

        assert_eq!(upsert.apply(&existing), existing);
    }

    #[test]
    fn upsert_moves_status_with_a_change_of_upstream_while_status_is_unlocked() {
        let mut closed = upsert();
        closed.upstream = Some(Some(Upstream::Closed));
        let done = closed.apply(&example()).meta;
        assert_eq!(done.status, Status::Done);
        assert_eq!(done.upstream, Some(Upstream::Closed));

        let mut reopened_task = example();
        reopened_task.meta = done;
        assert_eq!(upsert().apply(&reopened_task).meta.status, Status::Open);
    }

    #[test]
    fn task_reads_every_upstream_value() {
        for (value, upstream) in [
            ("open", Upstream::Open),
            ("draft", Upstream::Draft),
            ("merged", Upstream::Merged),
            ("closed", Upstream::Closed),
        ] {
            let text = EXAMPLE.replacen("upstream: open", &format!("upstream: {value}"), 1);

            let task = Task::parse(&text).unwrap();

            assert_eq!(task.meta.upstream, Some(upstream));
        }
    }

    #[test]
    fn upsert_moves_status_when_upstream_crosses_between_open_and_done() {
        for (from, to, status) in [
            (Some(Upstream::Draft), Upstream::Merged, Status::Done),
            (Some(Upstream::Open), Upstream::Merged, Status::Done),
            (Some(Upstream::Draft), Upstream::Closed, Status::Done),
            (Some(Upstream::Merged), Upstream::Open, Status::Open),
            (Some(Upstream::Closed), Upstream::Draft, Status::Open),
            (None, Upstream::Draft, Status::Open),
            (None, Upstream::Merged, Status::Done),
        ] {
            let mut existing = example();
            existing.meta.status = Status::Doing;
            existing.meta.upstream = from;
            let mut upsert = upsert();
            upsert.upstream = Some(Some(to));

            let task = upsert.apply(&existing).meta;

            assert_eq!(task.status, status, "{from:?} to {to:?}");
            assert_eq!(task.upstream, Some(to));
        }
    }

    #[test]
    fn upsert_leaves_status_alone_when_upstream_stays_on_its_side() {
        for (from, to) in [
            (Upstream::Draft, Upstream::Open),
            (Upstream::Open, Upstream::Draft),
            (Upstream::Closed, Upstream::Merged),
            (Upstream::Merged, Upstream::Closed),
        ] {
            let mut existing = example();
            existing.meta.status = Status::Doing;
            existing.meta.upstream = Some(from);
            let mut upsert = upsert();
            upsert.upstream = Some(Some(to));

            let task = upsert.apply(&existing).meta;

            assert_eq!(task.status, Status::Doing, "{from:?} to {to:?}");
            assert_eq!(task.upstream, Some(to));
        }
    }

    #[test]
    fn upsert_leaves_status_alone_when_upstream_does_not_change() {
        let mut dropped = example();
        dropped.meta.status = Status::Dropped;
        assert_eq!(upsert().apply(&dropped).meta.status, Status::Dropped);
    }

    #[test]
    fn upsert_leaves_a_locked_status_alone_but_still_records_upstream() {
        let mut doing = example();
        doing.meta.status = Status::Doing;
        doing.meta.locked = vec![Lockable::Status];
        let mut closed = upsert();
        closed.upstream = Some(Some(Upstream::Closed));

        let task = closed.apply(&doing).meta;

        assert_eq!(task.status, Status::Doing);
        assert_eq!(task.upstream, Some(Upstream::Closed));
    }

    #[test]
    fn upsert_fills_an_empty_category_as_a_rule() {
        let mut uncategorized = example();
        uncategorized.meta.category = None;
        uncategorized.meta.triage = None;

        let task = upsert().apply(&uncategorized).meta;

        assert_eq!(task.category.as_deref(), Some("review"));
        assert_eq!(task.triage, Some(Triage::RULE));
    }

    #[test]
    fn upsert_never_replaces_a_category_already_set() {
        for by in [TriageBy::Rule, TriageBy::Model] {
            let mut set = example();
            set.meta.category = Some("ci".into());
            set.meta.triage = Some(Triage {
                by,
                confidence: None,
            });
            assert_eq!(upsert().apply(&set), set, "replaced a {by:?} category");
        }
    }

    #[test]
    fn upsert_from_another_source_adds_a_link_once() {
        let mut mail = upsert();
        mail.source = "mail".into();
        mail.external_id = "m1".into();

        let linked = mail.apply(&example());
        let again = mail.apply(&linked);

        let link = Link {
            source: "mail".into(),
            external_id: "m1".into(),
        };
        assert_eq!(linked.meta.links, [link.clone()]);
        assert_eq!(again.meta.links, [link]);
        assert_eq!(upsert().apply(&example()).meta.links, []);
    }

    #[test]
    fn upsert_records_its_key_only_on_a_task_without_one() {
        let mut keyed = upsert();
        keyed.key = Some("github:acme/shop#412".into());
        assert_eq!(
            keyed.create("id", "now").meta.key.as_deref(),
            Some("github:acme/shop#412")
        );
        assert_eq!(
            keyed.apply(&example()).meta.key.as_deref(),
            Some("github:acme/shop#412")
        );

        let mut other = example();
        other.meta.key = Some("github:acme/shop#1".into());
        assert_eq!(keyed.apply(&other), other);
    }

    #[test]
    fn upsert_leaves_a_locked_category_alone() {
        let mut set = example();
        set.meta.category = Some("ci".into());
        set.meta.triage = Some(Triage {
            by: TriageBy::Person,
            confidence: None,
        });
        set.meta.locked = vec![Lockable::Category];

        assert_eq!(upsert().apply(&set), set);
    }

    /// An upsert as a source sends it, so a key can be left out or given as `null`.
    fn upsert_params(extra: serde_json::Value) -> Upsert {
        let mut params = serde_json::json!({
            "source": "github",
            "external_id": "9876543210",
            "title": "Review requested: acme/shop#412",
        });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(params).unwrap()
    }

    #[test]
    fn upsert_without_url_or_upstream_keeps_them() {
        let upsert = upsert_params(serde_json::json!({}));
        assert_eq!(upsert.apply(&example()), example());
    }

    #[test]
    fn upsert_with_a_null_url_or_upstream_clears_them_and_leaves_status() {
        let mut done = example();
        done.meta.status = Status::Done;
        let upsert = upsert_params(serde_json::json!({"url": null, "upstream": null}));

        let task = upsert.apply(&done).meta;

        assert_eq!(task.url, None);
        assert_eq!(task.upstream, None);
        assert_eq!(task.status, Status::Done);
    }

    #[test]
    fn upsert_creates_null_url_and_upstream_whether_left_out_or_null() {
        for extra in [
            serde_json::json!({}),
            serde_json::json!({"url": null, "upstream": null}),
        ] {
            let task = upsert_params(extra).create("id", "now").meta;
            assert_eq!(task.url, None);
            assert_eq!(task.upstream, None);
            assert_eq!(task.status, Status::Open);
        }
    }

    #[test]
    fn upsert_without_a_category_keeps_the_one_there() {
        let mut upsert = upsert();
        upsert.category = None;
        assert_eq!(upsert.apply(&example()), example());
    }

    #[test]
    fn task_needs_triage_without_a_category() {
        let mut task = example().meta;
        task.category = None;
        task.triage = None;
        assert!(needs_triage(&task, &categories("")));
    }

    #[test]
    fn task_needs_triage_when_its_category_is_not_in_the_file() {
        let file = categories(
            "[[category]]\nname = \"review\"\ndescription = \"d\"\n\
             [[category]]\nname = \"ci\"\ndescription = \"d\"\n",
        );
        assert!(!needs_triage(&example().meta, &file));

        let mut task = example().meta;
        task.category = Some("chores".into());
        assert!(needs_triage(&task, &file));
    }

    #[test]
    fn task_with_any_category_is_triaged_when_no_categories_are_defined() {
        let mut task = example().meta;
        task.category = Some("chores".into());
        assert!(!needs_triage(&task, &Categories::default()));
        assert!(!needs_triage(
            &task,
            &categories("[triage]\nthreshold = 0.5\n")
        ));

        task.triage = Some(Triage {
            by: TriageBy::Model,
            confidence: Some(0.4),
        });
        assert!(needs_triage(&task, &Categories::default()));
    }

    #[test]
    fn task_needs_triage_below_the_threshold() {
        let file = |threshold: &str| {
            categories(&format!(
                "{threshold}[[category]]\nname = \"review\"\ndescription = \"d\"\n"
            ))
        };
        let mut task = example().meta;
        task.triage = Some(Triage {
            by: TriageBy::Model,
            confidence: Some(0.69),
        });
        assert!(needs_triage(&task, &file("")));
        assert!(!needs_triage(&task, &file("[triage]\nthreshold = 0.5\n")));

        task.triage = Some(Triage {
            by: TriageBy::Model,
            confidence: Some(0.7),
        });
        assert!(!needs_triage(&task, &file("")));
    }
}
