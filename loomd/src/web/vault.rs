//! Every plan and task in the vault, and what follows from seeing them together.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use serde_json::json;

use super::Failure;
use super::connection::Connection;
use super::pages::PlanEntry;

pub(super) struct Vault {
    pub(super) plans: Vec<PlanEntry>,
    pub(super) tasks: Vec<TaskEntry>,
}

/// A task as `task.list` gives it.
#[derive(Clone, Deserialize)]
pub(super) struct TaskEntry {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) status: String,
    pub(super) plan: Option<String>,
    pub(super) blocked: bool,
    #[serde(deserialize_with = "distinct")]
    pub(super) blocked_by: Vec<String>,
    pub(super) parent: Option<String>,
    pub(super) repo: Option<String>,
    pub(super) priority: String,
    pub(super) claimed_by: Option<String>,
    pub(super) archived: bool,
}

/// Reads `blocked_by` without its repeats, which loomd keeps.
pub(super) fn distinct<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    let mut ids = Vec::<String>::deserialize(from)?;
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    Ok(ids)
}

/// Where a task is on its way to done. The board has a column for each but `Dropped`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Waiting,
    Ready,
    Doing,
    Done,
    Dropped,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            State::Waiting => "waiting",
            State::Ready => "ready",
            State::Doing => "doing",
            State::Done => "done",
            State::Dropped => "dropped",
        })
    }
}

impl Vault {
    /// Asks loomd for everything at once.
    pub(super) async fn load(loomd: &Arc<Connection>) -> Result<Vault, Failure> {
        let every_plan = json!({"status": ["proposed", "in_progress", "completed", "archived"]});
        let live = json!({"status": ["open", "doing", "done", "dropped"]});
        let (plans, mut tasks, archived) = tokio::try_join!(
            loomd.call("plan.list", every_plan),
            loomd.call::<Vec<TaskEntry>>("task.list", live),
            loomd.call::<Vec<TaskEntry>>("task.list", json!({"archived": true})),
        )?;
        // A task archived between the two lists can be in both.
        tasks.retain(|t| !archived.iter().any(|a| a.id == t.id));
        tasks.extend(archived);
        Ok(Vault { plans, tasks })
    }

    pub(super) fn task(&self, id: &str) -> Option<&TaskEntry> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub(super) fn plan(&self, slug: &str) -> Option<&PlanEntry> {
        self.plans.iter().find(|p| p.slug == slug)
    }

    /// The steps of a plan, without the dropped ones.
    pub(super) fn steps(&self, slug: &str) -> Vec<&TaskEntry> {
        let mut steps = self.every_step(slug);
        steps.retain(|t| self.state_of(t) != State::Dropped);
        steps
    }

    pub(super) fn dropped_steps(&self, slug: &str) -> Vec<&TaskEntry> {
        let mut steps = self.every_step(slug);
        steps.retain(|t| self.state_of(t) == State::Dropped);
        steps
    }

    fn every_step(&self, slug: &str) -> Vec<&TaskEntry> {
        let tasks = self.tasks.iter();
        tasks.filter(|t| t.plan.as_deref() == Some(slug)).collect()
    }

    /// The plan a task is in, unless that no longer exists.
    pub(super) fn plan_of(&self, task: &TaskEntry) -> Option<&PlanEntry> {
        self.plan(task.plan.as_deref()?)
    }

    /// The state of a task with this status. An open one is ready when a session could claim it
    /// now, as `loom task list --ready` has it; a plan that no longer exists holds nothing back.
    pub(super) fn state(&self, status: &str, blocked: bool, plan: Option<&str>) -> State {
        let started = plan
            .and_then(|slug| self.plan(slug))
            .is_none_or(|p| p.status == "in_progress");
        match status {
            "doing" => State::Doing,
            "done" => State::Done,
            "dropped" => State::Dropped,
            "open" if started && !blocked => State::Ready,
            _ => State::Waiting,
        }
    }

    pub(super) fn state_of(&self, task: &TaskEntry) -> State {
        self.state(&task.status, task.blocked, task.plan.as_deref())
    }
}

/// Who holds a claim, in short: the last part of the worktree's path in
/// `<session>@<worktree>`, or a claim without a path as it is.
pub(super) fn holder(claimed_by: &str) -> &str {
    claimed_by
        .split_once("@/")
        .map(|(_, path)| last_part(path))
        .filter(|name| !name.is_empty())
        .unwrap_or(claimed_by)
}

/// The last part of a path.
pub(super) fn last_part(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(plans: &[(&str, &str)]) -> Vault {
        let plan = |(slug, status): &(&str, &str)| {
            let progress = json!({"open": 0, "doing": 0, "done": 0, "dropped": 0});
            serde_json::from_value(json!({"slug": slug, "title": slug, "status": status,
                                          "repos": [], "progress": progress}))
            .unwrap()
        };
        Vault {
            plans: plans.iter().map(plan).collect(),
            tasks: vec![],
        }
    }

    #[test]
    fn a_task_has_the_state_its_status_blockers_and_plan_give_it() {
        let vault = vault(&[
            ("idea", "proposed"),
            ("now", "in_progress"),
            ("over", "completed"),
        ]);
        for (status, blocked, plan, expected) in [
            ("open", false, None, State::Ready),
            ("open", true, None, State::Waiting),
            ("open", false, Some("now"), State::Ready),
            ("open", true, Some("now"), State::Waiting),
            ("open", false, Some("idea"), State::Waiting),
            ("open", false, Some("over"), State::Waiting),
            ("open", false, Some("gone"), State::Ready),
            ("doing", false, Some("now"), State::Doing),
            ("doing", true, Some("now"), State::Doing),
            ("done", true, Some("idea"), State::Done),
            ("dropped", true, Some("now"), State::Dropped),
            ("invented", false, None, State::Waiting),
        ] {
            let state = vault.state(status, blocked, plan);

            assert_eq!(state, expected, "{status}, blocked {blocked}, in {plan:?}");
        }
    }

    #[test]
    fn a_claim_is_named_after_its_worktree() {
        for (claimed_by, expected) in [
            ("claude-01JD@/src/shop-tax", "shop-tax"),
            ("claude-01JD@/src/shop-tax/", "shop-tax"),
            ("me@/src/a@b/shop", "shop"),
            ("anton", "anton"),
            ("me@laptop", "me@laptop"),
            ("me@/", "me@/"),
        ] {
            assert_eq!(holder(claimed_by), expected);
        }
    }
}
