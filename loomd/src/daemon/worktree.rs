//! `worktree.get`: the tasks and plan steps that point at a directory's git worktree.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::tasks::{active, categories, invalid};
use super::{RpcError, Shared, State, canonical, repo};
use crate::index::TaskRow;

#[derive(Deserialize)]
pub(super) struct GetParams {
    worktree: PathBuf,
    /// Add the archived tasks to the live ones.
    #[serde(default)]
    archived: bool,
}

/// Reads git without holding the state lock. A directory git cannot place is an error unless some
/// task names it, as one does whose worktree has been deleted.
pub(super) fn get(shared: &Shared, params: GetParams) -> Result<Value, RpcError> {
    if !params.worktree.is_absolute() {
        return Err(invalid(format!(
            "worktree must be an absolute path: {}",
            params.worktree.display()
        )));
    }
    let placed = repo::placed(&params.worktree);
    let worktree = match &placed {
        Ok(placed) => placed.info.worktree.clone(),
        Err(_) => resolved(&params.worktree),
    };

    let state = shared.lock();
    let pointing = state.tasks_pointing_at(&worktree, params.archived)?;
    let repo = match placed {
        Ok(placed) => state.names.of(&placed),
        Err(e) if pointing.is_empty() => return Err(e.into()),
        Err(_) => None,
    };
    let categories = categories(&state)?;
    let mut tasks = Vec::new();
    for row in pointing {
        let mut task = state.task_entry_json(&row, &categories)?;
        task["step_of"] = state.step_of(&row)?;
        tasks.push(task);
    }
    Ok(json!({"worktree": worktree, "repo": repo, "tasks": tasks}))
}

impl State {
    /// Every live task whose `worktree` is `top`, and with `archived` the archived ones, oldest
    /// first.
    fn tasks_pointing_at(&self, top: &Path, archived: bool) -> Result<Vec<TaskRow>, RpcError> {
        let mut rows = self.index.tasks()?;
        rows.retain(|row| archived || !row.archived);
        rows.retain(|row| {
            let worktree = row.meta.worktree.as_deref().map(Path::new);
            // One written by hand may go through a symlink.
            worktree.is_some_and(|worktree| worktree == top || resolved(worktree) == top)
        });
        Ok(rows)
    }

    /// The open and doing plan steps whose worktree is `top`, each as `{id, title, plan}`.
    pub(super) fn steps_at(&self, top: &Path) -> Result<Value, RpcError> {
        let rows = self.tasks_pointing_at(top, false)?;
        let steps = rows
            .iter()
            .filter(|row| row.meta.plan.is_some() && active(&row.meta))
            .map(|row| {
                let meta = &row.meta;
                json!({"id": meta.id, "title": meta.title, "plan": meta.plan})
            });
        Ok(steps.collect())
    }

    /// The slug, title and status of the plan the task at `row` is a step of, or null.
    fn step_of(&self, row: &TaskRow) -> Result<Value, RpcError> {
        let Some(slug) = &row.meta.plan else {
            return Ok(Value::Null);
        };
        let plans = self.index.plans_by_slug(slug)?;
        Ok(plans.first().map_or(
            Value::Null,
            |plan| json!({"slug": slug, "title": plan.meta.title, "status": plan.meta.status}),
        ))
    }
}

/// `path` as [`canonical`] gives it, or for one that is gone, its name in its resolved parent.
fn resolved(path: &Path) -> PathBuf {
    match (path.exists(), path.parent(), path.file_name()) {
        (false, Some(parent), Some(name)) => canonical(parent).join(name),
        _ => canonical(path),
    }
}
