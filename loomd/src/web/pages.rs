//! What each page shows: the parts of loomd's answers it needs, and the templates over them.
//!
//! The structs name only the fields a page shows, so one that a newer loomd adds is ignored.

use askama::Template;
use askama::filters::Safe;
use serde::Deserialize;

use super::address::{self, Address};
use super::board::{Board, Filters};
use super::graph::Graph;
use super::markdown;
use super::vault::{State, TaskEntry, Vault, distinct, holder};

#[derive(Template)]
#[template(path = "error.html")]
pub(super) struct ErrorPage {
    pub(super) title: &'static str,
    pub(super) message: String,
}

#[derive(Template)]
#[template(path = "plans.html")]
pub(super) struct PlansPage {
    sections: [(&'static str, Vec<PlanEntry>); 3],
}

impl PlansPage {
    pub(super) fn new(plans: Vec<PlanEntry>) -> PlansPage {
        let (archived, live): (Vec<_>, Vec<_>) =
            plans.into_iter().partition(|p| p.status == "archived");
        let (completed, active) = live.into_iter().partition(|p| p.status == "completed");
        PlansPage {
            sections: [
                ("Active", active),
                ("Completed", completed),
                ("Archived", archived),
            ],
        }
    }
}

#[derive(Deserialize)]
pub(super) struct PlanEntry {
    pub(super) slug: String,
    pub(super) title: String,
    pub(super) status: String,
    repos: Vec<String>,
    pub(super) progress: Progress,
}

impl PlanEntry {
    /// Whether it has steps and none of them has work left.
    pub(super) fn is_finished(&self) -> bool {
        let progress = &self.progress;
        progress.done + progress.dropped > 0 && progress.open + progress.doing == 0
    }
}

#[derive(Deserialize)]
pub(super) struct Progress {
    open: usize,
    doing: usize,
    pub(super) done: usize,
    pub(super) dropped: usize,
}

impl Progress {
    /// The steps that count towards the plan. A dropped one does not, as in Neovim.
    pub(super) fn total(&self) -> usize {
        self.open + self.doing + self.done
    }
}

#[derive(Template)]
#[template(path = "plan.html")]
pub(super) struct PlanPage<'a> {
    pub(super) plan: Plan,
    pub(super) steps: Steps<'a>,
    pub(super) view: View,
    /// Each way to see the steps, and its address.
    pub(super) views: [(View, String); 2],
    pub(super) dropped: Vec<&'a TaskEntry>,
    pub(super) address: Address,
    pub(super) panel: Option<Panel>,
}

/// A plan's steps, in one of its views.
pub(super) enum Steps<'a> {
    Board(Board<'a>),
    Graph(Graph<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum View {
    Board,
    Graph,
}

impl View {
    /// The page of plan `slug` that shows its steps this way.
    pub(super) fn of_plan(self, slug: &str, open: &str) -> Address {
        let path = format!("/plans/{}", address::segment(slug));
        Address::Board {
            path: match self {
                View::Board => path,
                View::Graph => path + "/graph",
            },
            filters: Filters {
                task: open.to_owned(),
                ..Filters::default()
            },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Plan {
    slug: String,
    title: String,
    status: String,
    created: String,
    goal: Option<String>,
    repos: Vec<String>,
    doc: Option<String>,
    body: String,
    progress: Progress,
    replies: Vec<Reply>,
}

#[derive(Deserialize)]
pub(super) struct Reply {
    /// A task's `request` names its author `by`.
    #[serde(alias = "by")]
    pub(super) author: String,
    pub(super) at: String,
    pub(super) body: String,
}

#[derive(Template)]
#[template(path = "task.html")]
pub(super) struct TaskPage {
    pub(super) detail: Detail,
    pub(super) address: Address,
}

/// The task open beside a board, or why it cannot be shown.
#[derive(Template)]
#[template(path = "panel.html")]
pub(super) struct Panel {
    pub(super) id: String,
    pub(super) detail: Result<Detail, String>,
    pub(super) address: Address,
}

impl Panel {
    /// The panel for task `id`, given what loomd answered for it.
    pub(super) fn new(
        id: &str,
        task: Result<Task, String>,
        vault: &Vault,
        address: &Address,
    ) -> Panel {
        Panel {
            id: id.to_owned(),
            detail: task.map(|task| Detail::new(task, vault)),
            address: address.clone(),
        }
    }
}

/// Rendering a [`Panel`] has escaped its text already.
impl askama::filters::HtmlSafe for Panel {}

/// All there is to show about one task.
pub(super) struct Detail {
    task: Task,
    state: State,
    blockers: Vec<Blocker>,
    blocks: Vec<Related>,
}

/// A task named in `blocked_by`, and what loomd knows of it, which is nothing once it is deleted.
struct Blocker {
    id: String,
    found: Option<Related>,
}

/// A task on another task's page.
struct Related {
    entry: TaskEntry,
    state: State,
}

impl Detail {
    /// Finds the task's blockers, and the tasks it blocks, in `vault`.
    pub(super) fn new(task: Task, vault: &Vault) -> Detail {
        let related = |entry: &TaskEntry| Related {
            entry: entry.clone(),
            state: vault.state_of(entry),
        };
        let blocker = |id: &String| Blocker {
            id: id.clone(),
            found: vault.task(id).map(related),
        };
        let blockers = task.blocked_by.iter().map(blocker).collect();
        let blocked = vault.tasks.iter();
        let blocks = blocked
            .filter(|t| t.blocked_by.contains(&task.id))
            .map(related)
            .collect();
        Detail {
            state: vault.state(&task.status, task.blocked, task.plan.as_deref()),
            task,
            blockers,
            blocks,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Task {
    id: String,
    title: String,
    status: String,
    created: String,
    url: Option<String>,
    repo: Option<String>,
    worktree: Option<String>,
    category: Option<String>,
    tags: Vec<String>,
    priority: String,
    plan: Option<String>,
    blocked: bool,
    #[serde(deserialize_with = "distinct")]
    blocked_by: Vec<String>,
    claimed_by: Option<String>,
    archived: bool,
    request: Option<Reply>,
    body: String,
    research: Option<Research>,
    replies: Vec<Reply>,
}

#[derive(Deserialize)]
struct Research {
    text: String,
}

/// Markdown from the vault, rendered.
pub(super) fn rendered(text: &str) -> Safe<String> {
    Safe(markdown::html(text))
}

/// loomd's `2026-11-15T09:12:00Z` as a person reads it; anything else as it is.
pub(super) fn when(at: &str) -> String {
    match at.split_once('T') {
        Some((day, time)) if time.len() == 9 && time.ends_with('Z') && time.is_ascii() => {
            format!("{day} {} UTC", &time[..5])
        }
        _ => at.to_owned(),
    }
}

/// A status as a person reads it.
pub(super) fn words(status: &str) -> String {
    status.replace('_', " ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::text;
    use super::*;

    #[test]
    fn a_plan_with_fields_loom_web_does_not_know_still_has_a_page() {
        let plan = json!({
            "slug": "now", "title": "Now", "status": "paused", "created": "soon", "goal": null,
            "repos": [], "doc": null, "body": "", "replies": [], "labels": {"new": 1},
            "progress": {"open": 1, "doing": 0, "done": 0, "dropped": 0, "waiting": 1},
            "tree": [], "messages": [1],
        });
        let step = json!({"id": "1", "title": "One", "status": "invented", "plan": "now",
                          "blocked": false, "blocked_by": [], "parent": null, "repo": null,
                          "priority": "normal", "claimed_by": null, "archived": false});
        let vault = Vault {
            plans: vec![],
            tasks: vec![serde_json::from_value(step).unwrap()],
        };

        let page = PlanPage {
            plan: serde_json::from_value(plan).unwrap(),
            steps: Steps::Board(Board::of_plan(&vault, "now", Address::Pages)),
            view: View::Board,
            views: [(View::Board, String::new()), (View::Graph, String::new())],
            dropped: vec![],
            address: Address::Pages,
            panel: None,
        };
        let page = text(&page, String::new()).unwrap();

        assert!(page.contains("paused"), "{page}");
        assert!(page.contains(">One</span>"), "{page}");
        assert!(page.contains("soon"), "{page}");
    }

    #[test]
    fn a_task_with_fields_loom_web_does_not_know_still_has_a_page() {
        let task = json!({
            "id": "1", "title": "One", "status": "waiting", "created": "soon", "url": null,
            "repo": null, "worktree": null, "category": null, "tags": [], "priority": "normal",
            "plan": null, "blocked": true, "blocked_by": ["2"], "claimed_by": null,
            "archived": false, "request": null, "body": "", "replies": [],
            "research": {"file": "/r.md", "text": "Found.", "comments": []}, "messages": [1],
        });
        let entry = json!({"id": "2", "title": "Two", "status": "paused", "plan": null,
                           "blocked": false, "blocked_by": ["1"], "parent": null, "repo": null,
                           "priority": "normal", "claimed_by": null, "archived": false,
                           "messages": [1]});

        let task = serde_json::from_value(task).unwrap();
        let entry = serde_json::from_value(entry).unwrap();
        let vault = Vault {
            plans: vec![],
            tasks: vec![entry],
        };
        let page = TaskPage {
            detail: Detail::new(task, &vault),
            address: Address::Pages,
        };
        let page = text(&page, String::new()).unwrap();

        assert_eq!(page.matches(">Two</a>").count(), 2, "{page}");
    }

    #[test]
    fn a_time_is_shown_to_the_minute() {
        assert_eq!(when("2026-11-15T09:12:00Z"), "2026-11-15 09:12 UTC");
        assert_eq!(when("yesterday"), "yesterday");
    }
}
