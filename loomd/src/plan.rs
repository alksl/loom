//! A plan file, `plans/<slug>.md`: YAML frontmatter between `---` lines, then the overview as a
//! markdown body. The plan's steps are task files, so nothing here knows about them.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::note::{self, Reply};
use crate::task::Comment;

pub use crate::note::{Error, Result};

/// Serializes as the frontmatter fields with `body` alongside them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    #[serde(flatten)]
    pub meta: Frontmatter,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontmatter {
    pub slug: String,
    pub created: String,
    pub title: String,
    pub status: Status,
    /// Counts the changes to the plan's content; loomd writes it, and a file without it is at 0.
    #[serde(default)]
    pub revision: u64,
    /// One sentence saying when the plan is met; sessions working it keep going until then.
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default)]
    pub doc: Option<String>,
    /// Comments on lines of the plan's documents, until a session clears each.
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default)]
    pub replies: Vec<Reply>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Proposed,
    InProgress,
    Completed,
    Archived,
}

const MAX_SLUG_BYTES: usize = 64;

/// Whether `slug` matches `[a-z0-9]+(-[a-z0-9]+)*` and is at most 64 bytes.
pub fn valid_slug(slug: &str) -> bool {
    slug.len() <= MAX_SLUG_BYTES
        && slug.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

impl Plan {
    pub fn parse(text: &str) -> Result<Plan> {
        let (meta, body) = note::parse_file(text)?;
        Ok(Plan { meta, body })
    }

    pub fn render(&self) -> Result<String> {
        note::render_file(&self.meta, &self.body)
    }

    pub fn read(path: &Path) -> Result<Plan> {
        Plan::parse(&std::fs::read_to_string(path)?)
    }
}

/// Writes a whole plan, replacing any file at `path`.
pub fn write(path: &Path, plan: &Plan) -> Result<()> {
    note::write_file(path, &plan.meta, &plan.body)
}

/// A plan as [`update`] wrote it, and the names of the fields that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Updated {
    pub plan: Plan,
    pub changed: Vec<String>,
}

/// Rewrites the plan at `path` to what `edit` makes of it as it is on disk now, splicing only the
/// fields that changed, as [`crate::task::update`] does.
pub fn update(path: &Path, edit: impl FnMut(&Plan) -> Plan) -> Result<Updated> {
    update_to(path, path, edit)
}

/// [`update`], writing the result to `dest` and leaving the file at `path` as it was.
pub fn update_to(path: &Path, dest: &Path, mut edit: impl FnMut(&Plan) -> Plan) -> Result<Updated> {
    let changes = note::write_changes_to(
        path,
        dest,
        |meta: &Frontmatter, body: &str| {
            let plan = edit(&Plan {
                meta: meta.clone(),
                body: body.to_owned(),
            });
            (plan.meta, plan.body)
        },
        || {},
    )?;
    Ok(Updated {
        plan: Plan {
            meta: changes.meta,
            body: changes.body,
        },
        changed: changes.changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"---
slug: loom-tasks
created: 2026-11-15T09:00:00Z
title: "loom v2: tasks, plans and triage"
status: proposed         # proposed | in_progress | completed | archived
repos: [acme/shop]
doc: null
replies: []
---
The overview: why the plan exists and how its steps fit together.
"#;

    fn example() -> Plan {
        Plan::parse(EXAMPLE).unwrap()
    }

    #[test]
    fn plan_parses_every_field_of_the_example() {
        assert_eq!(
            example(),
            Plan {
                meta: Frontmatter {
                    slug: "loom-tasks".into(),
                    created: "2026-11-15T09:00:00Z".into(),
                    title: "loom v2: tasks, plans and triage".into(),
                    status: Status::Proposed,
                    revision: 0,
                    goal: None,
                    repos: vec!["acme/shop".into()],
                    doc: None,
                    comments: vec![],
                    replies: vec![],
                },
                body: "The overview: why the plan exists and how its steps fit together.\n".into(),
            }
        );
    }

    #[test]
    fn plan_round_trips_every_status_with_a_doc_and_replies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.md");
        for status in [
            Status::Proposed,
            Status::InProgress,
            Status::Completed,
            Status::Archived,
        ] {
            let mut plan = example();
            plan.meta.status = status;
            plan.meta.doc = Some("/src/shop/docs/tasks.md".into());
            plan.meta.replies = vec![Reply {
                author: "claude".into(),
                at: "2026-11-15T10:00:00Z".into(),
                body: "Decided to keep claims without a TTL.".into(),
            }];
            write(&path, &plan).unwrap();
            assert_eq!(Plan::read(&path).unwrap(), plan);
        }
    }

    #[test]
    fn plan_status_is_written_in_snake_case() {
        let mut plan = example();
        plan.meta.status = Status::InProgress;
        assert!(plan.render().unwrap().contains("\nstatus: in_progress\n"));
    }

    #[test]
    fn plan_rejects_an_unknown_status_and_a_missing_frontmatter() {
        let text = EXAMPLE.replacen("status: proposed", "status: started", 1);
        assert!(matches!(Plan::parse(&text), Err(Error::Yaml(_))));
        assert!(matches!(
            Plan::parse("overview\n"),
            Err(Error::NoFrontmatter)
        ));
    }

    #[test]
    fn plan_update_splices_only_the_changed_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.md");
        std::fs::write(&path, EXAMPLE).unwrap();

        let updated = update(&path, |plan| {
            let mut plan = plan.clone();
            plan.meta.status = Status::InProgress;
            plan
        })
        .unwrap();

        assert_eq!(updated.changed, ["status"]);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            EXAMPLE.replace(
                "status: proposed         # proposed | in_progress | completed | archived\n",
                "status: in_progress\n"
            )
        );
        assert_eq!(Plan::read(&path).unwrap(), updated.plan);
    }

    #[test]
    fn plan_update_to_writes_the_spliced_plan_at_another_path_and_keeps_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.md");
        let dest = dir.path().join("archive/plan.md");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&path, EXAMPLE).unwrap();

        let updated = update_to(&path, &dest, |plan| {
            let mut plan = plan.clone();
            plan.meta.status = Status::Archived;
            plan
        })
        .unwrap();

        assert_eq!(updated.changed, ["status"]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), EXAMPLE);
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            EXAMPLE.replace(
                "status: proposed         # proposed | in_progress | completed | archived\n",
                "status: archived\n"
            )
        );
    }

    #[test]
    fn plan_slugs_follow_the_pattern() {
        for good in ["loom-tasks", "v2", "a-1-b", &"a".repeat(64)] {
            assert!(valid_slug(good), "rejected {good}");
        }
        for bad in [
            "",
            "Loom",
            "loom_tasks",
            "-loom",
            "loom-",
            "loom--tasks",
            "loom tasks",
            "lööm",
            &"a".repeat(65),
        ] {
            assert!(!valid_slug(bad), "accepted {bad}");
        }
    }
}
