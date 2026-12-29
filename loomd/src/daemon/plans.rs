//! The `plan.*` methods, a plan's progress and tree, and the `plan.changed` events a request sends
//! once its task events are out.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::documents::{left_by_plan, on_research, without_comment};
use super::tasks::{OneOrMany, Step, categories, check_repo, invalid, repos};
use super::{
    ALREADY_EXISTS, ARCHIVED, DUPLICATE_ID, NOT_FOUND, PLAN_NOT_COMPLETE, PLAN_NOT_IN_PROGRESS,
    PLAN_NOT_PROPOSED, PLAN_REVISED, PLAN_UNFINISHED, RpcError, State, now,
};
use crate::categories::Categories;
use crate::index::{PlanRow, TaskRow};
use crate::note::Reply;
use crate::plan::{self, Frontmatter, Plan, Status};
use crate::task::{self, Comment, Task, present};

/// The tasks of a plan's tree, counted by status.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct Progress {
    open: usize,
    doing: usize,
    done: usize,
    dropped: usize,
}

impl Progress {
    fn unfinished(&self) -> bool {
        self.open + self.doing > 0
    }
}

fn completable(status: Status, progress: Progress) -> bool {
    status == Status::InProgress && !progress.unfinished()
}

/// The plans one request touched, each with its progress before the request, so `plan.changed`
/// goes out once per plan, after the request's task events.
#[derive(Default)]
pub(super) struct Batch {
    plans: Vec<Touch>,
    /// Who made the request, echoed on `plan.changed` so a session can skip its own revisions.
    pub(super) by: Option<String>,
}

/// The `changed` names that make a new revision: the plan's content, its steps, its replies.
const REVISING: [&str; 7] = ["title", "body", "goal", "repos", "doc", "replies", "steps"];

pub(super) struct Touch {
    slug: String,
    progress: Progress,
    changed: Vec<String>,
    /// Each step that came to the plan, as `{id, title}`.
    new_steps: Vec<Value>,
    /// `added` or `archived`, set to true in the event.
    flag: Option<&'static str>,
}

impl Touch {
    /// Adds `field` to what changed, once.
    pub(super) fn mark(&mut self, field: &str) {
        if !self.changed.iter().any(|f| f == field) {
            self.changed.push(field.to_owned());
        }
    }

    pub(super) fn add_step(&mut self, step: &task::Frontmatter) {
        self.new_steps
            .push(json!({"id": step.id, "title": step.title}));
    }
}

impl Batch {
    /// Records that this request may change the plan `slug`, keeping its progress as it was
    /// before the first touch.
    pub(super) fn touch(&mut self, state: &State, slug: &str) -> Result<&mut Touch, RpcError> {
        let at = match self.plans.iter().position(|t| t.slug == slug) {
            Some(at) => at,
            None => {
                self.plans.push(Touch {
                    slug: slug.to_owned(),
                    progress: state.progress(slug)?,
                    changed: vec![],
                    new_steps: vec![],
                    flag: None,
                });
                self.plans.len() - 1
            }
        };
        Ok(&mut self.plans[at])
    }
}

impl State {
    pub(super) fn find_plan(&self, slug: &str) -> Result<PlanRow, RpcError> {
        let mut rows = self.index.plans_by_slug(slug)?;
        match rows.len() {
            0 => Err(RpcError::new(NOT_FOUND, format!("no plan has slug {slug}"))),
            1 => Ok(rows.remove(0)),
            _ => {
                let files: Vec<_> = rows.iter().map(|r| r.file.display().to_string()).collect();
                Err(RpcError::new(
                    DUPLICATE_ID,
                    format!("plan {slug} is in more than one file: {}", files.join(", ")),
                ))
            }
        }
    }

    /// The plan `slug`, unless it is archived.
    pub(super) fn writable_plan(&self, slug: &str) -> Result<PlanRow, RpcError> {
        let row = self.find_plan(slug)?;
        if row.archived {
            return Err(RpcError::new(ARCHIVED, format!("plan {slug} is archived")));
        }
        Ok(row)
    }

    fn progress(&self, slug: &str) -> Result<Progress, RpcError> {
        let mut progress = Progress::default();
        for row in self.index.tasks_in_plan(slug)? {
            match row.meta.status {
                task::Status::Open => progress.open += 1,
                task::Status::Doing => progress.doing += 1,
                task::Status::Done => progress.done += 1,
                task::Status::Dropped => progress.dropped += 1,
            }
        }
        Ok(progress)
    }

    fn add_plan_computed(
        &self,
        value: &mut Value,
        meta: &Frontmatter,
        file: &Path,
    ) -> Result<(), RpcError> {
        let progress = self.progress(&meta.slug)?;
        value["repos"] = json!(self.names.resolve_all(&meta.repos));
        value["file"] = json!(file);
        value["progress"] = json!(progress);
        value["completable"] = json!(completable(meta.status, progress));
        Ok(())
    }

    /// A plan as the protocol's Plan shape, with only the comments on its research, and without
    /// `tree`, `research` and `documents`.
    fn plan_json(&self, file: &Path) -> Result<Value, RpcError> {
        let plan = Plan::read(file)?;
        let mut value = serde_json::to_value(&plan).expect("a plan serializes to JSON");
        value["comments"] = json!(on_research(&plan.meta.comments));
        self.add_plan_computed(&mut value, &plan.meta, file)?;
        Ok(value)
    }

    /// The plan `slug` as `plan.get` returns it: a Plan with its `tree`, its research's text and
    /// the names of its documents.
    fn whole_plan_json(&self, slug: &str) -> Result<Value, RpcError> {
        let row = self.find_plan(slug)?;
        let mut value = self.plan_json(&row.file)?;
        value["tree"] = self.tree(slug, &categories(self)?)?;
        self.add_documents(&mut value, &row.try_into()?)?;
        Ok(value)
    }

    fn plan_entry_json(&self, row: &PlanRow) -> Result<Value, RpcError> {
        let mut value = serde_json::to_value(&row.meta).expect("a plan serializes to JSON");
        let fields = value.as_object_mut().unwrap();
        fields.remove("replies");
        fields.remove("comments");
        self.add_plan_computed(&mut value, &row.meta, &row.file)?;
        Ok(value)
    }

    /// The plan's top-level steps as TaskEntries, each with its `children`. A task whose parent
    /// is not in the plan is shown at the top level rather than lost.
    fn tree(&self, slug: &str, categories: &Categories) -> Result<Value, RpcError> {
        let rows = self.index.tasks_in_plan(slug)?;
        let ids: HashSet<&str> = rows.iter().map(|r| r.meta.id.as_str()).collect();
        let top = rows
            .iter()
            .filter(|r| r.meta.parent.as_deref().is_none_or(|p| !ids.contains(p)));
        top.map(|row| self.node(row, &rows, categories)).collect()
    }

    fn node(
        &self,
        row: &TaskRow,
        rows: &[TaskRow],
        categories: &Categories,
    ) -> Result<Value, RpcError> {
        let mut value = self.task_entry_json(row, categories)?;
        let children = rows
            .iter()
            .filter(|r| r.meta.parent.as_deref() == Some(row.meta.id.as_str()))
            .map(|child| self.node(child, rows, categories))
            .collect::<Result<Vec<_>, _>>()?;
        value["children"] = json!(children);
        Ok(value)
    }

    /// Indexes a plan file loomd just wrote and adds the fields it changed to `batch`.
    fn plan_written(
        &mut self,
        batch: &mut Batch,
        file: &Path,
        plan: &Plan,
        changed: Vec<String>,
    ) -> Result<(), RpcError> {
        self.seen_plans.insert(file.to_owned(), plan.clone());
        self.index.upsert(file)?;
        batch.touch(self, &plan.meta.slug)?.changed.extend(changed);
        Ok(())
    }

    /// Rewrites the plan with `slug`, then indexes it and adds it to `batch`.
    fn write_plan(
        &mut self,
        batch: &mut Batch,
        file: &Path,
        edit: impl FnMut(&Plan) -> Plan,
    ) -> Result<(), RpcError> {
        let updated = plan::update(file, edit)?;
        if !updated.changed.is_empty() {
            self.plan_written(batch, file, &updated.plan, updated.changed)?;
        }
        Ok(())
    }

    /// Stores `comment` on the plan at `row` and announces it.
    pub(super) fn comment_on_plan(
        &mut self,
        row: &PlanRow,
        comment: Comment,
    ) -> Result<(), RpcError> {
        let mut batch = Batch::default();
        self.write_plan(&mut batch, &row.file, |plan| {
            let mut plan = plan.clone();
            plan.meta.comments.push(comment.clone());
            plan
        })?;
        self.finish(batch);
        let mut event = self.plan_json(&row.file)?;
        event["comment"] = json!(comment);
        self.emit("plan.commented", None, event);
        Ok(())
    }

    /// Removes the comment `id` on the document `name` of the plan at `row`.
    pub(super) fn clear_plan_comment(
        &mut self,
        row: &PlanRow,
        name: &str,
        id: &str,
    ) -> Result<(), RpcError> {
        let plan = Plan::read(&row.file)?;
        let owner = row.clone().try_into()?;
        let left = without_comment(&plan.meta.comments, &owner, name, id)?;
        let mut batch = Batch::default();
        self.write_plan(&mut batch, &row.file, |plan| {
            let mut plan = plan.clone();
            plan.meta.comments = left.clone();
            plan
        })?;
        self.finish(batch);
        Ok(())
    }

    /// Indexes and announces a plan file a person saved; `before` is the plan loomd last knew.
    pub(super) fn plan_saved(
        &mut self,
        file: &Path,
        before: Option<&Plan>,
        plan: &Plan,
    ) -> Result<(), RpcError> {
        let mut batch = Batch::default();
        match before {
            Some(before) => {
                let changed = super::watch::changed_fields(
                    &before.meta,
                    &plan.meta,
                    before.body != plan.body,
                );
                self.plan_written(&mut batch, file, plan, changed)?;
            }
            None => {
                self.plan_written(&mut batch, file, plan, vec![])?;
                batch.touch(self, &plan.meta.slug)?.flag = Some("added");
            }
        }
        self.finish(batch);
        Ok(())
    }

    /// Sends `plan.changed` with `deleted: true` for a plan file that is gone.
    pub(super) fn plan_deleted(&mut self, row: &PlanRow) -> Result<(), RpcError> {
        self.index.remove(&row.file)?;
        self.seen_plans.remove(&row.file);
        let progress = self.progress(&row.meta.slug)?;
        let params = json!({
            "slug": row.meta.slug, "file": row.file, "status": row.meta.status,
            "progress": progress, "completable": completable(row.meta.status, progress),
            "changed": [], "new_steps": [], "deleted": true, "revision": row.meta.revision,
        });
        self.emit("plan.changed", None, params);
        Ok(())
    }

    /// Sends `plan.changed` for each plan in `batch` whose file was written, that was added or
    /// archived, or whose progress moved.
    pub(super) fn finish(&mut self, batch: Batch) {
        for touch in batch.plans {
            if let Err(e) = self.announce(touch, batch.by.as_deref()) {
                eprintln!("loomd: plan.changed: {}", e.message);
            }
        }
    }

    /// Writes the next revision into the plan at `file` and returns it.
    fn bump_revision(&mut self, file: &Path) -> Result<u64, RpcError> {
        let updated = plan::update(file, |plan| {
            let mut plan = plan.clone();
            plan.meta.revision += 1;
            plan
        })?;
        self.seen_plans
            .insert(file.to_owned(), updated.plan.clone());
        self.index.upsert(file)?;
        Ok(updated.plan.meta.revision)
    }

    fn announce(&mut self, mut touch: Touch, by: Option<&str>) -> Result<(), RpcError> {
        let Ok(row) = self.find_plan(&touch.slug) else {
            // A task can name a plan that doesn't exist; there is nothing to announce.
            return Ok(());
        };
        let progress = self.progress(&touch.slug)?;
        if touch.flag.is_some() {
            // A plan added or archived with its steps is one change, not a revision.
            touch.changed.retain(|field| field != "steps");
            touch.new_steps.clear();
        }
        if progress != touch.progress && touch.flag != Some("added") {
            touch.changed.push("progress".to_owned());
        }
        if touch.changed.is_empty() && touch.flag.is_none() {
            return Ok(());
        }
        let revised = touch.flag.is_none()
            && touch
                .changed
                .iter()
                .any(|field| REVISING.contains(&field.as_str()));
        let mut revision = row.meta.revision;
        if revised {
            revision = self.bump_revision(&row.file)?;
            touch.mark("revision");
        }
        let mut params = json!({
            "slug": row.meta.slug, "file": row.file, "status": row.meta.status,
            "progress": progress, "completable": completable(row.meta.status, progress),
            "changed": touch.changed, "new_steps": touch.new_steps, "revision": revision,
        });
        if let Some(flag) = touch.flag {
            params[flag] = json!(true);
        }
        if let Some(by) = by {
            params["by"] = json!(by);
        }
        self.emit("plan.changed", None, params);
        Ok(())
    }
}

fn check_doc(doc: Option<&str>) -> Result<(), RpcError> {
    match doc {
        Some(doc) if !Path::new(doc).is_absolute() => {
            Err(invalid(format!("doc must be an absolute path: {doc}")))
        }
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
pub(super) struct AddParams {
    slug: String,
    title: String,
    #[serde(default)]
    body: String,
    goal: Option<String>,
    #[serde(default)]
    repos: Vec<String>,
    doc: Option<String>,
    #[serde(default)]
    steps: Vec<Step>,
}

pub(super) fn add(state: &mut State, params: AddParams) -> Result<Value, RpcError> {
    if !plan::valid_slug(&params.slug) {
        return Err(invalid(format!("bad slug {:?}", params.slug)));
    }
    check_doc(params.doc.as_deref())?;
    if !state.index.plans_by_slug(&params.slug)?.is_empty() {
        return Err(RpcError::new(
            ALREADY_EXISTS,
            format!("plan {} already exists", params.slug),
        ));
    }
    if let Some(dir) = left_by_plan(&state.vault, &params.slug) {
        return Err(RpcError::new(
            ALREADY_EXISTS,
            format!(
                "{} holds documents of an earlier plan {}; move or delete them first",
                dir.display(),
                params.slug
            ),
        ));
    }
    let categories = categories(state)?;
    let known = repos(state)?;
    for repo in &params.repos {
        check_repo(&known, repo)?;
    }
    let slug = params.slug;
    let repos = state.names.resolve_all(&params.repos);
    let repo = only_repo(&repos);
    let tasks = params
        .steps
        .into_iter()
        .map(|step| {
            let task = state.prepare_task(&categories, &known, step.into_add(&slug, None))?;
            Ok(with_repo(task, repo))
        })
        .collect::<Result<Vec<_>, RpcError>>()?;

    let plan = Plan {
        meta: Frontmatter {
            slug: slug.clone(),
            created: now(),
            title: params.title,
            status: Status::Proposed,
            revision: 0,
            goal: params.goal,
            repos,
            doc: params.doc,
            comments: vec![],
            replies: vec![],
        },
        body: params.body,
    };
    let dir = state.vault.join("plans");
    let file = dir.join(format!("{slug}.md"));
    plan::write(&file, &plan)?;
    let mut batch = Batch::default();
    state.plan_written(&mut batch, &file, &plan, vec![])?;
    batch.touch(state, &slug)?.flag = Some("added");
    for task in tasks {
        state.create_task(&mut batch, &categories, task)?;
    }
    state.finish(batch);
    state.whole_plan_json(&slug)
}

/// The plan's repo when `repos` names exactly one.
fn only_repo(repos: &[String]) -> Option<&String> {
    match repos {
        [repo] => Some(repo),
        _ => None,
    }
}

/// `task` with `repo` filled in when neither the step nor its worktree gave it one.
fn with_repo(mut task: Task, repo: Option<&String>) -> Task {
    if task.meta.repo.is_none() {
        task.meta.repo = repo.cloned();
    }
    task
}

#[derive(Deserialize)]
pub(super) struct SlugParams {
    slug: String,
}

pub(super) fn get(state: &State, params: SlugParams) -> Result<Value, RpcError> {
    state.whole_plan_json(&params.slug)
}

#[derive(Deserialize)]
pub(super) struct ListParams {
    status: Option<OneOrMany<Status>>,
    repo: Option<String>,
}

pub(super) fn list(state: &State, params: ListParams) -> Result<Value, RpcError> {
    let statuses = match params.status {
        Some(status) => status.into_vec(),
        None => vec![Status::Proposed, Status::InProgress, Status::Completed],
    };
    let names = |repos: &[String], want: &str| repos.iter().any(|r| state.names.is_same(r, want));
    let mut entries = Vec::new();
    for row in state.index.plans()? {
        if statuses.contains(&row.meta.status)
            && params
                .repo
                .as_ref()
                .is_none_or(|want| names(&row.meta.repos, want))
        {
            entries.push(state.plan_entry_json(&row)?);
        }
    }
    Ok(Value::Array(entries))
}

#[derive(Deserialize)]
pub(super) struct SetParams {
    slug: String,
    title: Option<String>,
    body: Option<String>,
    #[serde(default, deserialize_with = "present")]
    goal: Option<Option<String>>,
    repos: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    doc: Option<Option<String>>,
    revision: Option<u64>,
    by: Option<String>,
}

/// Fails with `-32015` when the caller's `revision` is not the plan's current one.
fn check_revision(row: &PlanRow, revision: Option<u64>) -> Result<(), RpcError> {
    let current = row.meta.revision;
    match revision {
        Some(seen) if seen != current => {
            let mut error = RpcError::new(
                PLAN_REVISED,
                format!(
                    "plan {} is at revision {current}, not {seen}; re-read it with plan.get",
                    row.meta.slug
                ),
            );
            error.data = Some(json!({"revision": current}));
            Err(error)
        }
        _ => Ok(()),
    }
}

pub(super) fn set(state: &mut State, params: SetParams) -> Result<Value, RpcError> {
    let row = state.writable_plan(&params.slug)?;
    check_revision(&row, params.revision)?;
    if let Some(doc) = &params.doc {
        check_doc(doc.as_deref())?;
    }
    let known = repos(state)?;
    for repo in params.repos.iter().flatten() {
        check_repo(&known, repo)?;
    }
    let names = Arc::clone(&state.names);
    let repos = params.repos.map(|repos| names.resolve_all(&repos));
    let mut batch = Batch {
        by: params.by.clone(),
        ..Batch::default()
    };
    state.write_plan(&mut batch, &row.file, |plan| {
        let mut plan = plan.clone();
        if let Some(title) = &params.title {
            plan.meta.title = title.clone();
        }
        if let Some(body) = &params.body {
            plan.body = body.clone();
        }
        if let Some(goal) = &params.goal {
            plan.meta.goal = goal.clone();
        }
        // Repos that the stored ones read as already leave those.
        if let Some(repos) = &repos
            && names.resolve_all(&plan.meta.repos) != *repos
        {
            plan.meta.repos = repos.clone();
        }
        if let Some(doc) = &params.doc {
            plan.meta.doc = doc.clone();
        }
        plan
    })?;
    state.finish(batch);
    state.plan_json(&row.file)
}

#[derive(Deserialize)]
pub(super) struct ReplyParams {
    slug: String,
    author: String,
    body: String,
    by: Option<String>,
}

pub(super) fn reply(state: &mut State, params: ReplyParams) -> Result<Value, RpcError> {
    let row = state.writable_plan(&params.slug)?;
    let reply = Reply {
        author: params.author,
        at: now(),
        body: params.body,
    };
    let mut batch = Batch {
        by: params.by.clone(),
        ..Batch::default()
    };
    state.write_plan(&mut batch, &row.file, |plan| {
        let mut plan = plan.clone();
        plan.meta.replies.push(reply.clone());
        plan
    })?;
    state.finish(batch);
    state.plan_json(&row.file)
}

#[derive(Deserialize)]
pub(super) struct ExpandParams {
    slug: String,
    parent: Option<String>,
    steps: Vec<Step>,
    revision: Option<u64>,
    by: Option<String>,
}

pub(super) fn expand(state: &mut State, params: ExpandParams) -> Result<Value, RpcError> {
    let row = state.writable_plan(&params.slug)?;
    // The answer lists the plan's documents, so a slug that can have none fails before any write.
    super::documents::Owner::try_from(row.clone())?;
    check_revision(&row, params.revision)?;
    if !matches!(row.meta.status, Status::Proposed | Status::InProgress) {
        return Err(RpcError::new(
            PLAN_NOT_IN_PROGRESS,
            format!("plan {} is {}", params.slug, json!(row.meta.status)),
        ));
    }
    if let Some(parent) = &params.parent {
        let task = state.find_task(parent)?;
        if task.meta.plan.as_deref() != Some(params.slug.as_str()) {
            return Err(invalid(format!(
                "task {parent} is not in plan {}",
                params.slug
            )));
        }
    }
    let categories = categories(state)?;
    let known = repos(state)?;
    let plan_repos = state.names.resolve_all(&row.meta.repos);
    let tasks = params
        .steps
        .into_iter()
        .map(|step| {
            let task = state.prepare_task(
                &categories,
                &known,
                step.into_add(&params.slug, params.parent.clone()),
            )?;
            Ok(with_repo(task, only_repo(&plan_repos)))
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    let mut batch = Batch {
        by: params.by.clone(),
        ..Batch::default()
    };
    for task in tasks {
        state.create_task(&mut batch, &categories, task)?;
    }
    state.finish(batch);
    state.whole_plan_json(&params.slug)
}

/// Moves the plan `slug` from `from` to `to`, failing with `code` from any other status.
fn transition(
    state: &mut State,
    slug: &str,
    from: Status,
    to: Status,
    code: i64,
) -> Result<Value, RpcError> {
    let row = state.writable_plan(slug)?;
    if row.meta.status != from {
        return Err(RpcError::new(
            code,
            format!(
                "plan {slug} is {}, not {}",
                json!(row.meta.status),
                json!(from)
            ),
        ));
    }
    let mut batch = Batch::default();
    state.write_plan(&mut batch, &row.file, |plan| {
        let mut plan = plan.clone();
        plan.meta.status = to;
        plan
    })?;
    state.finish(batch);
    state.plan_json(&row.file)
}

pub(super) fn start(state: &mut State, params: SlugParams) -> Result<Value, RpcError> {
    transition(
        state,
        &params.slug,
        Status::Proposed,
        Status::InProgress,
        PLAN_NOT_PROPOSED,
    )
}

pub(super) fn complete(state: &mut State, params: SlugParams) -> Result<Value, RpcError> {
    let row = state.writable_plan(&params.slug)?;
    if row.meta.status == Status::InProgress {
        let unfinished: Vec<_> = state
            .index
            .tasks_in_plan(&params.slug)?
            .into_iter()
            .filter(|t| matches!(t.meta.status, task::Status::Open | task::Status::Doing))
            .map(|t| format!("{} ({})", t.meta.id, t.meta.title))
            .collect();
        if !unfinished.is_empty() {
            return Err(RpcError::new(
                PLAN_UNFINISHED,
                format!(
                    "plan {} has unfinished tasks: {}",
                    params.slug,
                    unfinished.join(", ")
                ),
            ));
        }
    }
    transition(
        state,
        &params.slug,
        Status::InProgress,
        Status::Completed,
        PLAN_NOT_IN_PROGRESS,
    )
}

#[derive(Deserialize)]
pub(super) struct ArchiveParams {
    slug: String,
    body: String,
}

/// Writes the doc, moves the plan's tasks and the documents of both to the archive, then writes the
/// archived plan to `archive/plans/` and removes it from `plans/`. Until that last step the plan
/// stays completed in `plans/`, so a failure part-way can be retried.
pub(super) fn archive(state: &mut State, params: ArchiveParams) -> Result<Value, RpcError> {
    // A move cut off after the archived copy was written leaves one plan, by `created`, in both
    // places; the live one is redone, replacing the copy.
    let row = match &state.index.plans_by_slug(&params.slug)?[..] {
        [a, b] if a.archived != b.archived && a.meta.created == b.meta.created => {
            if a.archived { b } else { a }.clone()
        }
        _ => state.writable_plan(&params.slug)?,
    };
    if row.meta.status != Status::Completed {
        return Err(RpcError::new(
            PLAN_NOT_COMPLETE,
            format!(
                "plan {} is {}, not completed",
                params.slug,
                json!(row.meta.status)
            ),
        ));
    }
    let owner = row.clone().try_into()?;
    let mut steps = Vec::new();
    for task in state.index.tasks_in_plan(&params.slug)? {
        if !task.archived {
            steps.push((task.clone().try_into()?, task));
        }
    }
    let doc = match &row.meta.doc {
        Some(doc) => PathBuf::from(doc),
        None => state.vault.join("docs").join(format!("{}.md", params.slug)),
    };
    if let Some(dir) = doc.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&doc, &params.body)?;

    let mut batch = Batch::default();
    batch.touch(state, &params.slug)?;
    let tasks_dir = state.vault.join("archive/tasks");
    for (owner, task) in &steps {
        // Its documents go first, so a retry never finds an archived task that left them behind.
        state.archive_documents(owner)?;
        let dest = tasks_dir.join(task.file.file_name().expect("a task file has a name"));
        std::fs::rename(&task.file, &dest)?;
        state.index.remove(&task.file)?;
        state.index.upsert(&dest)?;
        if let Some(seen) = state.seen_tasks.remove(&task.file) {
            state.seen_tasks.insert(dest.clone(), seen);
        }
        state.emit_task_changed(&task.meta, &dest, vec![], Some("archived"))?;
    }

    state.archive_documents(&owner)?;
    let plans_dir = state.vault.join("archive/plans");
    let dest = plans_dir.join(format!("{}.md", params.slug));
    let doc = doc.to_string_lossy().into_owned();
    let updated = plan::update_to(&row.file, &dest, |plan| {
        let mut plan = plan.clone();
        plan.meta.status = Status::Archived;
        plan.meta.doc = Some(doc.clone());
        plan
    })?;
    std::fs::remove_file(&row.file)?;
    state.index.remove(&row.file)?;
    state.seen_plans.remove(&row.file);
    state.plan_written(&mut batch, &dest, &updated.plan, updated.changed)?;
    batch.touch(state, &params.slug)?.flag = Some("archived");
    state.finish(batch);
    state.end_plan_follows(&params.slug);
    state.whole_plan_json(&params.slug)
}
