//! The `task.*` methods, and what the plan methods and the watcher share with them: a task's JSON,
//! the checks every task write makes, and the write that indexes and announces a task.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::documents::{RESEARCH, Remark, Replacement, Section, on_research, without_comment};
use super::names::Names;
use super::plans::Batch;
use super::{
    ALREADY_CLAIMED, ALREADY_EXISTS, ARCHIVED, BLOCKED, DUPLICATE_ID, INVALID_PARAMS, NOT_FOUND,
    PLAN_NOT_IN_PROGRESS, RpcError, State, TASK_CLOSED, canonical, now, repo,
};
use crate::categories::Categories;
use crate::index::{Kind, TaskRow};
use crate::note::Reply;
use crate::plan;
use crate::repos::Repos;
use crate::task::{
    self, Comment, Frontmatter, Lockable, Priority, Request, Status, Task, Triage, TriageBy,
    Upsert, present,
};

/// One value or a list of them, as `task.list` and `plan.list` take `status`.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

impl<T> OneOrMany<T> {
    pub(super) fn into_vec(self) -> Vec<T> {
        match self {
            OneOrMany::One(one) => vec![one],
            OneOrMany::Many(many) => many,
        }
    }
}

/// `categories.toml` as it is now. It is read for each request, so a change applies at once.
pub(super) fn categories(state: &State) -> Result<Categories, RpcError> {
    Ok(Categories::load(&state.vault.join("categories.toml"))?)
}

/// `repos.toml` as it is now, read for each request like `categories.toml`.
pub(super) fn repos(state: &State) -> Result<Repos, RpcError> {
    Ok(Repos::load(&state.vault.join("repos.toml"))?)
}

/// Fails unless a write may name the repo `name`.
pub(super) fn check_repo(repos: &Repos, name: &str) -> Result<(), RpcError> {
    if repos.accepts(name) {
        Ok(())
    } else {
        Err(invalid(format!("repo {name:?} is not in repos.toml")))
    }
}

pub(super) fn active(meta: &Frontmatter) -> bool {
    matches!(meta.status, Status::Open | Status::Doing)
}

/// The error for claiming a task with open blockers, naming each with its title and holder.
fn blocked_error(id: &str, blockers: &[TaskRow]) -> RpcError {
    let names: Vec<String> = blockers
        .iter()
        .map(|row| {
            let holder = match &row.meta.claimed_by {
                Some(by) => format!("claimed by {by}"),
                None => "unclaimed".to_owned(),
            };
            format!("{} \"{}\" ({holder})", row.meta.id, row.meta.title)
        })
        .collect();
    RpcError::new(
        BLOCKED,
        format!("task {id} is blocked by {}", names.join(", ")),
    )
}

/// Whether the task is open or doing and needs triage: the state `task.needs_triage` announces.
fn active_needs(meta: &Frontmatter, categories: &Categories) -> bool {
    matches!(meta.status, Status::Open | Status::Doing) && task::needs_triage(meta, categories)
}

fn lock(meta: &mut Frontmatter, field: Lockable) {
    if !meta.locked.contains(&field) {
        meta.locked.push(field);
    }
}

pub(super) fn invalid(message: impl ToString) -> RpcError {
    RpcError::new(INVALID_PARAMS, message)
}

/// Writes `category` with its `triage`, which defaults to a person's. A category set by a person
/// or Claude is locked against upserts.
fn set_category(
    meta: &mut Frontmatter,
    categories: &Categories,
    category: Option<String>,
    triage: Option<Triage>,
) -> Result<(), RpcError> {
    let Some(name) = category else {
        if triage.is_some() {
            return Err(invalid("triage is null exactly when category is"));
        }
        meta.category = None;
        meta.triage = None;
        return Ok(());
    };
    if !categories.accepts(&name) {
        return Err(invalid(format!(
            "category {name:?} is not in categories.toml"
        )));
    }
    let triage = triage.unwrap_or(Triage {
        by: TriageBy::Person,
        confidence: None,
    });
    check_confidence(triage)?;
    meta.category = Some(name);
    meta.triage = Some(triage);
    if matches!(triage.by, TriageBy::Claude | TriageBy::Person) {
        lock(meta, Lockable::Category);
    }
    Ok(())
}

fn check_confidence(triage: Triage) -> Result<(), RpcError> {
    match triage.confidence {
        Some(c) if !(0.0..=1.0).contains(&c) => Err(invalid("confidence is from 0 to 1")),
        _ => Ok(()),
    }
}

/// A worktree resolved to the top of its git worktree, and what its repo goes by, when it has a
/// name.
pub(super) struct Worktree {
    path: String,
    repo: Option<String>,
}

fn resolve_worktree(names: &Names, path: &Path) -> Result<Worktree, RpcError> {
    let placed = repo::placed(path)?;
    Ok(Worktree {
        path: placed.info.worktree.to_string_lossy().into_owned(),
        repo: names.of(&placed),
    })
}

fn set_worktree(meta: &mut Frontmatter, worktree: Option<&Worktree>) {
    match worktree {
        Some(worktree) => {
            meta.worktree = Some(worktree.path.clone());
            if meta.repo.is_none() {
                meta.repo = worktree.repo.clone();
            }
        }
        None => meta.worktree = None,
    }
}

impl State {
    pub(super) fn find_task(&self, id: &str) -> Result<TaskRow, RpcError> {
        let mut rows = self.index.tasks_by_id(id)?;
        match rows.len() {
            0 => Err(RpcError::new(NOT_FOUND, format!("no task has id {id}"))),
            1 => Ok(rows.remove(0)),
            _ => Err(duplicates(&format!("task id {id}"), &rows)),
        }
    }

    /// The task with `id`, unless it is archived.
    fn writable_task(&self, id: &str) -> Result<TaskRow, RpcError> {
        let row = self.find_task(id)?;
        if row.archived {
            return Err(RpcError::new(ARCHIVED, format!("task {id} is archived")));
        }
        Ok(row)
    }

    fn is_archived_task(&self, file: &Path) -> bool {
        self.index.kind(file) == Some(Kind::Task { archived: true })
    }

    /// Whether a task in `blocked_by` is open or doing.
    fn blocked(&self, meta: &Frontmatter) -> Result<bool, RpcError> {
        Ok(!self.open_blockers(meta)?.is_empty())
    }

    /// The tasks in `blocked_by` that are open or doing.
    fn open_blockers(&self, meta: &Frontmatter) -> Result<Vec<TaskRow>, RpcError> {
        let mut open = Vec::new();
        for id in &meta.blocked_by {
            let rows = self.index.tasks_by_id(id)?;
            open.extend(rows.into_iter().filter(|row| active(&row.meta)));
        }
        Ok(open)
    }

    /// Sends `task.unblocked` for each open or doing task that `closed`, a blocker just done,
    /// dropped or deleted, was the last open blocker of.
    pub(super) fn emit_unblocked(&mut self, closed: &str) -> Result<(), RpcError> {
        for row in self.index.tasks()? {
            let meta = &row.meta;
            if row.archived
                || !active(meta)
                || !meta.blocked_by.iter().any(|id| id == closed)
                || self.blocked(meta)?
            {
                continue;
            }
            self.emit_task_unblocked(meta);
        }
        Ok(())
    }

    fn emit_task_unblocked(&mut self, meta: &Frontmatter) {
        let params = json!({"id": meta.id, "title": meta.title, "claimed_by": meta.claimed_by,
                            "plan": meta.plan, "repo": meta.repo, "worktree": meta.worktree});
        self.emit("task.unblocked", meta.worktree.as_deref(), params);
    }

    fn add_task_computed(
        &self,
        value: &mut Value,
        meta: &Frontmatter,
        file: &Path,
        archived: bool,
        categories: &Categories,
    ) -> Result<(), RpcError> {
        self.names.name_in(value);
        value["file"] = json!(file);
        value["needs_triage"] = json!(task::needs_triage(meta, categories));
        value["blocked"] = json!(self.blocked(meta)?);
        value["archived"] = json!(archived);
        Ok(())
    }

    /// A task as the protocol's Task shape, with only the comments on its research.
    pub(super) fn task_json(
        &self,
        task: &Task,
        file: &Path,
        categories: &Categories,
    ) -> Result<Value, RpcError> {
        let mut value = serde_json::to_value(task).expect("a task serializes to JSON");
        value["comments"] = json!(on_research(&task.meta.comments));
        let archived = self.is_archived_task(file);
        self.add_task_computed(&mut value, &task.meta, file, archived, categories)?;
        Ok(value)
    }

    /// A task as the protocol's TaskEntry shape.
    pub(super) fn task_entry_json(
        &self,
        row: &TaskRow,
        categories: &Categories,
    ) -> Result<Value, RpcError> {
        let mut value = serde_json::to_value(&row.meta).expect("a task serializes to JSON");
        value.as_object_mut().unwrap().remove("replies");
        self.add_task_computed(&mut value, &row.meta, &row.file, row.archived, categories)?;
        value["research"] = json!(self.has_research(row));
        Ok(value)
    }

    /// The task at `row` as `task.get` returns it: a Task with its research file's text, the
    /// names of its documents, and each comment moved to where its snippet is now, with a `state`.
    fn task_with_research_json(&self, row: &TaskRow) -> Result<Value, RpcError> {
        let task = Task::read(&row.file)?;
        let mut value = self.task_json(&task, &row.file, &categories(self)?)?;
        self.add_documents(&mut value, &row.clone().try_into()?)?;
        Ok(value)
    }

    /// Checks the ids a task names: every `blocked_by` exists, and a `parent` is in the same plan
    /// and makes no cycle. When the task leaves the plan `old_plan`, its children must not stay.
    fn check_tree(&self, meta: &Frontmatter, old_plan: Option<&str>) -> Result<(), RpcError> {
        for id in &meta.blocked_by {
            if self.index.tasks_by_id(id)?.is_empty() {
                return Err(RpcError::new(NOT_FOUND, format!("no task has id {id}")));
            }
        }
        if let Some(parent) = &meta.parent {
            if *parent == meta.id {
                return Err(invalid("a task can't be its own parent"));
            }
            let row = self.find_task(parent)?;
            if meta.plan.is_none() || row.meta.plan != meta.plan {
                return Err(invalid(format!(
                    "parent {parent} is not in the task's plan"
                )));
            }
            let mut next = row.meta.parent;
            while let Some(id) = next {
                if id == meta.id {
                    return Err(invalid(format!("parent {parent} makes a cycle")));
                }
                next = self
                    .index
                    .tasks_by_id(&id)?
                    .into_iter()
                    .next()
                    .and_then(|row| row.meta.parent);
            }
        }
        if let Some(old_plan) = old_plan
            && meta.plan.as_deref() != Some(old_plan)
        {
            let children = self.index.tasks_in_plan(old_plan)?;
            if let Some(child) = children
                .iter()
                .find(|row| row.meta.parent.as_deref() == Some(&meta.id))
            {
                return Err(invalid(format!(
                    "task {} has the child {} in plan {old_plan}",
                    meta.id, child.meta.id
                )));
            }
        }
        Ok(())
    }

    /// The task `task.add` would write, checked but not written.
    pub(super) fn prepare_task(
        &mut self,
        categories: &Categories,
        repos: &Repos,
        params: AddParams,
    ) -> Result<Task, RpcError> {
        if let Some(repo) = &params.repo {
            check_repo(repos, repo)?;
        }
        if params.source.is_some() != params.external_id.is_some() {
            return Err(invalid(
                "source and external_id come together or not at all",
            ));
        }
        if let (Some(source), Some(external_id)) = (&params.source, &params.external_id)
            && !self.index.tasks_by_pair(source, external_id)?.is_empty()
        {
            return Err(RpcError::new(
                ALREADY_EXISTS,
                format!("a task already has source {source} and external_id {external_id}"),
            ));
        }
        let worktree = params
            .worktree
            .as_deref()
            .map(|path| resolve_worktree(&self.names, path))
            .transpose()?;
        let mut meta = Frontmatter {
            id: self.next_id(),
            created: now(),
            title: params.title,
            status: params.status.unwrap_or(Status::Open),
            source: params.source,
            external_id: params.external_id,
            key: None,
            links: vec![],
            url: params.url,
            upstream: None,
            repo: params.repo,
            worktree: None,
            category: None,
            triage: None,
            tags: params.tags,
            priority: params.priority.unwrap_or_default(),
            plan: params.plan,
            parent: params.parent,
            blocked_by: params.blocked_by,
            claimed_by: None,
            claimed_at: None,
            locked: vec![],
            request: None,
            comments: vec![],
            replies: vec![],
        };
        if params.status.is_some() {
            lock(&mut meta, Lockable::Status);
        }
        match params.category {
            Some(category) => set_category(&mut meta, categories, Some(category), params.triage)?,
            None if params.triage.is_some() => {
                return Err(invalid("triage is null exactly when category is"));
            }
            None => {}
        }
        set_worktree(&mut meta, worktree.as_ref());
        self.check_tree(&meta, None)?;
        Ok(Task {
            meta,
            body: params.body,
        })
    }

    /// Writes a new task file, then indexes and announces it.
    pub(super) fn create_task(
        &mut self,
        batch: &mut Batch,
        categories: &Categories,
        task: Task,
    ) -> Result<(Task, PathBuf), RpcError> {
        let dir = self.vault.join("tasks");
        let file = dir.join(format!("{}.md", task.meta.id));
        task::write(&file, &task)?;
        self.task_written(batch, &file, None, &task, vec![], categories)?;
        Ok((task, file))
    }

    /// Rewrites the task at `file` to what `edit` makes of it, then indexes and announces it if
    /// anything changed.
    pub(super) fn write_task(
        &mut self,
        batch: &mut Batch,
        file: &Path,
        categories: &Categories,
        mut edit: impl FnMut(&Task) -> Task,
    ) -> Result<task::Updated, RpcError> {
        self.write_task_checked(batch, file, categories, |_, task| Ok(edit(task)))
    }

    /// As `write_task`, but `edit` may refuse; it reruns on each retry and refusing writes nothing.
    fn write_task_checked(
        &mut self,
        batch: &mut Batch,
        file: &Path,
        categories: &Categories,
        mut edit: impl FnMut(&State, &Task) -> Result<Task, RpcError>,
    ) -> Result<task::Updated, RpcError> {
        let mut before = None;
        let mut refused = None;
        let updated = task::update(file, |task| {
            before = Some(task.clone());
            refused = None;
            edit(self, task).unwrap_or_else(|error| {
                refused = Some(error);
                task.clone()
            })
        })?;
        if let Some(error) = refused {
            return Err(error);
        }
        if !updated.changed.is_empty() {
            let before = before.expect("update reads the task before editing it");
            let changed = updated.changed.clone();
            self.task_written(
                batch,
                file,
                Some(&before),
                &updated.task,
                changed,
                categories,
            )?;
        }
        Ok(updated)
    }

    /// Indexes and announces a task file that loomd or a person just wrote: `task.added` when
    /// there is no `before`, `task.changed` naming `changed` otherwise, then `task.needs_triage`
    /// when the write made it need triage. The plans it was and is in join `batch`.
    pub(super) fn task_written(
        &mut self,
        batch: &mut Batch,
        file: &Path,
        before: Option<&Task>,
        task: &Task,
        changed: Vec<String>,
        categories: &Categories,
    ) -> Result<(), RpcError> {
        let plans = [
            before.and_then(|b| b.meta.plan.clone()),
            task.meta.plan.clone(),
        ];
        let steps_changed = match before {
            None => true,
            Some(before) => {
                before.meta.plan != task.meta.plan
                    || before.meta.parent != task.meta.parent
                    || (before.meta.status != Status::Dropped
                        && task.meta.status == Status::Dropped)
            }
        };
        for plan in plans.iter().flatten() {
            let touch = batch.touch(self, plan)?;
            if steps_changed {
                touch.mark("steps");
            }
        }
        if let Some(plan) = &task.meta.plan
            && before.is_none_or(|before| before.meta.plan != task.meta.plan)
        {
            batch.touch(self, plan)?.add_step(&task.meta);
        }
        self.seen_tasks.insert(file.to_owned(), task.clone());
        self.index.upsert(file)?;
        let worktree = task.meta.worktree.as_deref();
        match before {
            None => {
                let value = self.task_json(task, file, categories)?;
                self.emit("task.added", worktree, value);
            }
            Some(_) => self.emit_task_changed(&task.meta, file, changed, None)?,
        }
        let needed = before.is_some_and(|before| active_needs(&before.meta, categories));
        if !needed && active_needs(&task.meta, categories) {
            let mut value = self.task_json(task, file, categories)?;
            if before.is_none() {
                value["added"] = json!(true);
            }
            self.emit("task.needs_triage", worktree, value);
        }
        if before.is_some_and(|before| active(&before.meta)) && !active(&task.meta) {
            self.emit_unblocked(&task.meta.id)?;
        }
        if let Some(before) = before
            && before.meta.blocked_by != task.meta.blocked_by
            && active(&task.meta)
            && !self.is_archived_task(file)
            && self.blocked(&before.meta)?
            && !self.blocked(&task.meta)?
        {
            self.emit_task_unblocked(&task.meta);
        }
        Ok(())
    }

    /// Sends `task.changed`, with `flag` (`deleted` or `archived`) set to true when given. It has
    /// all that a client says of the change, since the task may be gone when the event is read.
    pub(super) fn emit_task_changed(
        &mut self,
        meta: &Frontmatter,
        file: &Path,
        changed: Vec<String>,
        flag: Option<&str>,
    ) -> Result<(), RpcError> {
        let mut params = serde_json::to_value(meta).expect("a task serializes to JSON");
        let fields = params.as_object_mut().expect("a task is an object");
        fields.remove("replies");
        fields.remove("comments");
        params["body"] = json!(self.seen_tasks.get(file).map(|task| &task.body));
        params["file"] = json!(file);
        params["blocked"] = json!(self.blocked(meta)?);
        params["changed"] = json!(changed);
        if let Some(flag) = flag {
            params[flag] = json!(true);
        }
        self.emit("task.changed", meta.worktree.as_deref(), params);
        Ok(())
    }

    /// The task an upsert writes to: the one its `(source, external_id)` points at, else the live
    /// task with its `key`, else none.
    fn upsert_target(&self, upsert: &Upsert) -> Result<Option<TaskRow>, RpcError> {
        let mut rows = self
            .index
            .tasks_by_pair(&upsert.source, &upsert.external_id)?;
        if rows.is_empty()
            && let Some(key) = &upsert.key
        {
            rows = self.index.live_tasks_by_key(key)?;
        }
        match rows.len() {
            0 => Ok(None),
            1 => Ok(rows.pop()),
            _ => Err(duplicates(
                &format!(
                    "source {} and external_id {}",
                    upsert.source, upsert.external_id
                ),
                &rows,
            )),
        }
    }
}

/// `-32002`, naming every file that claims `what`.
fn duplicates(what: &str, rows: &[TaskRow]) -> RpcError {
    let files: Vec<_> = rows.iter().map(|r| r.file.display().to_string()).collect();
    RpcError::new(
        DUPLICATE_ID,
        format!("{what} is in more than one file: {}", files.join(", ")),
    )
}

#[derive(Deserialize)]
pub(super) struct AddParams {
    title: String,
    #[serde(default)]
    body: String,
    status: Option<Status>,
    source: Option<String>,
    external_id: Option<String>,
    url: Option<String>,
    repo: Option<String>,
    worktree: Option<PathBuf>,
    category: Option<String>,
    triage: Option<Triage>,
    #[serde(default)]
    tags: Vec<String>,
    priority: Option<Priority>,
    plan: Option<String>,
    parent: Option<String>,
    #[serde(default)]
    blocked_by: Vec<String>,
    by: Option<String>,
}

/// What `plan.add` and `plan.expand` take for each new task.
#[derive(Deserialize)]
pub(super) struct Step {
    title: String,
    #[serde(default)]
    body: String,
    category: Option<String>,
    triage: Option<Triage>,
    #[serde(default)]
    tags: Vec<String>,
    priority: Option<Priority>,
    repo: Option<String>,
    worktree: Option<PathBuf>,
    #[serde(default)]
    blocked_by: Vec<String>,
}

impl Step {
    pub(super) fn into_add(self, plan: &str, parent: Option<String>) -> AddParams {
        AddParams {
            title: self.title,
            body: self.body,
            status: None,
            source: None,
            external_id: None,
            url: None,
            repo: self.repo,
            worktree: self.worktree,
            category: self.category,
            triage: self.triage,
            tags: self.tags,
            priority: self.priority,
            plan: Some(plan.to_owned()),
            parent,
            blocked_by: self.blocked_by,
            by: None,
        }
    }
}

pub(super) fn add(state: &mut State, params: AddParams) -> Result<Value, RpcError> {
    let categories = categories(state)?;
    if let Some(plan) = &params.plan {
        state.writable_plan(plan)?;
    }
    let mut batch = Batch::default();
    batch.by = params.by.clone();
    let task = state.prepare_task(&categories, &repos(state)?, params)?;
    let (task, file) = state.create_task(&mut batch, &categories, task)?;
    state.finish(batch);
    state.task_json(&task, &file, &categories)
}

pub(super) fn upsert(state: &mut State, mut params: Upsert) -> Result<Value, RpcError> {
    let categories = categories(state)?;
    if let Some(category) = &params.category
        && !categories.accepts(category)
    {
        return Err(invalid(format!(
            "category {category:?} is not in categories.toml"
        )));
    }
    let mut batch = Batch::default();
    let result = match state.upsert_target(&params)? {
        Some(row) if row.archived => {
            let task = Task::read(&row.file)?;
            let task = state.task_json(&task, &row.file, &categories)?;
            json!({"created": false, "changed": [], "task": task})
        }
        Some(row) => {
            // A key another task holds stays with that task.
            if let Some(key) = &params.key
                && row.meta.key.is_none()
                && !state.index.live_tasks_by_key(key)?.is_empty()
            {
                params.key = None;
            }
            let updated = state.write_task(&mut batch, &row.file, &categories, |task| {
                params.apply(task)
            })?;
            let task = state.task_json(&updated.task, &row.file, &categories)?;
            json!({"created": false, "changed": updated.changed, "task": task})
        }
        None => {
            let worktree = params
                .worktree
                .as_deref()
                .map(|w| resolve_worktree(&state.names, Path::new(w)))
                .transpose()?;
            let id = state.next_id();
            let mut task = params.create(&id, &now());
            set_worktree(&mut task.meta, worktree.as_ref());
            let (task, file) = state.create_task(&mut batch, &categories, task)?;
            let task = state.task_json(&task, &file, &categories)?;
            json!({"created": true, "changed": [], "task": task})
        }
    };
    state.finish(batch);
    Ok(result)
}

#[derive(Deserialize)]
pub(super) struct IdParams {
    id: String,
}

pub(super) fn get(state: &State, params: IdParams) -> Result<Value, RpcError> {
    state.task_with_research_json(&state.find_task(&params.id)?)
}

#[derive(Deserialize)]
pub(super) struct ListParams {
    status: Option<OneOrMany<Status>>,
    category: Option<String>,
    plan: Option<String>,
    source: Option<String>,
    repo: Option<String>,
    worktree: Option<PathBuf>,
    claimed_by: Option<String>,
    claimed: Option<bool>,
    needs_triage: Option<bool>,
    requested: Option<bool>,
    commented: Option<bool>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    ready: bool,
}

/// Whether a task can be claimed and worked now, with no override.
fn ready(state: &State, meta: &Frontmatter) -> Result<bool, RpcError> {
    if meta.status != Status::Open || meta.claimed_by.is_some() || state.blocked(meta)? {
        return Ok(false);
    }
    match &meta.plan {
        Some(slug) => Ok(state.find_plan(slug)?.meta.status == plan::Status::InProgress),
        None => Ok(true),
    }
}

pub(super) fn list(state: &State, params: ListParams) -> Result<Value, RpcError> {
    let categories = categories(state)?;
    let statuses = match params.status {
        Some(status) => status.into_vec(),
        None if params.archived => vec![Status::Open, Status::Doing, Status::Done, Status::Dropped],
        None => vec![Status::Open, Status::Doing],
    };
    let worktree = params
        .worktree
        .map(|w| canonical(&w).to_string_lossy().into_owned());
    let matches = |want: &Option<String>, have: &Option<String>| {
        want.is_none() || want.as_deref() == have.as_deref()
    };
    let mut entries = Vec::new();
    for row in state.index.tasks()? {
        let meta = &row.meta;
        if row.archived == params.archived
            && statuses.contains(&meta.status)
            && matches(&params.category, &meta.category)
            && matches(&params.plan, &meta.plan)
            && matches(&params.source, &meta.source)
            && params.repo.as_ref().is_none_or(|want| {
                meta.repo
                    .as_ref()
                    .is_some_and(|have| state.names.is_same(have, want))
            })
            && matches(&worktree, &meta.worktree)
            && matches(&params.claimed_by, &meta.claimed_by)
            && params
                .claimed
                .is_none_or(|claimed| claimed == meta.claimed_by.is_some())
            && params
                .needs_triage
                .is_none_or(|needs| needs == task::needs_triage(meta, &categories))
            && params
                .requested
                .is_none_or(|requested| requested == meta.request.is_some())
            && params
                .commented
                .is_none_or(|commented| commented == !meta.comments.is_empty())
            && (!params.ready || ready(state, meta)?)
        {
            entries.push(state.task_entry_json(&row, &categories)?);
        }
    }
    Ok(Value::Array(entries))
}

#[derive(Deserialize)]
pub(super) struct SetParams {
    id: String,
    title: Option<String>,
    body: Option<String>,
    status: Option<Status>,
    #[serde(default, deserialize_with = "present")]
    url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    repo: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    worktree: Option<Option<PathBuf>>,
    #[serde(default, deserialize_with = "present")]
    category: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    triage: Option<Option<Triage>>,
    tags: Option<Vec<String>>,
    priority: Option<Priority>,
    #[serde(default, deserialize_with = "present")]
    plan: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    parent: Option<Option<String>>,
    blocked_by: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    request: Option<Option<Value>>,
    by: Option<String>,
}

/// `task` with the fields of `params` written, the given `worktree` already resolved. A `repo` that
/// the task's reads as already leaves the stored one.
fn apply_set(
    task: &Task,
    params: &SetParams,
    worktree: Option<Option<&Worktree>>,
    categories: &Categories,
    (repos, names): (&Repos, &Names),
) -> Result<Task, RpcError> {
    let mut task = task.clone();
    let meta = &mut task.meta;
    if let Some(title) = &params.title {
        meta.title = title.clone();
    }
    if let Some(body) = &params.body {
        task.body = body.clone();
    }
    if let Some(url) = &params.url {
        meta.url = url.clone();
    }
    if let Some(repo) = &params.repo {
        if let Some(name) = repo {
            check_repo(repos, name)?;
        }
        if meta.repo.as_deref().map(|stored| names.resolve(stored)) != *repo {
            meta.repo = repo.clone();
        }
    }
    if let Some(worktree) = worktree {
        set_worktree(meta, worktree);
    }
    if let Some(status) = params.status {
        meta.status = status;
        lock(meta, Lockable::Status);
        if status != Status::Doing {
            meta.claimed_by = None;
            meta.claimed_at = None;
        }
    }
    match (&params.category, params.triage) {
        (Some(category), triage) => {
            set_category(meta, categories, category.clone(), triage.flatten())?
        }
        (None, Some(Some(triage))) => {
            if meta.category.is_none() {
                return Err(invalid("triage is null exactly when category is"));
            }
            check_confidence(triage)?;
            meta.triage = Some(triage);
        }
        (None, Some(None)) if meta.category.is_some() => {
            return Err(invalid("triage is null exactly when category is"));
        }
        (None, _) => {}
    }
    if let Some(tags) = &params.tags {
        meta.tags = tags.clone();
    }
    if let Some(priority) = params.priority {
        meta.priority = priority;
    }
    if let Some(plan) = &params.plan {
        meta.plan = plan.clone();
    }
    if let Some(parent) = &params.parent {
        meta.parent = parent.clone();
    }
    if let Some(blocked_by) = &params.blocked_by {
        meta.blocked_by = blocked_by.clone();
    }
    match &params.request {
        Some(Some(_)) => return Err(invalid("task.set only clears request; use task.request")),
        Some(None) => meta.request = None,
        None => {}
    }
    Ok(task)
}

pub(super) fn set(state: &mut State, params: SetParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    let categories = categories(state)?;
    let repos = repos(state)?;
    let worktree = match &params.worktree {
        Some(Some(path)) => Some(Some(resolve_worktree(&state.names, path)?)),
        Some(None) => Some(None),
        None => None,
    };
    let worktree = worktree.as_ref().map(Option::as_ref);

    let mut batch = Batch::default();
    batch.by = params.by.clone();
    let updated =
        state.write_task_checked(&mut batch, &row.file, &categories, |state, current| {
            let checked = apply_set(
                current,
                &params,
                worktree,
                &categories,
                (&repos, &state.names),
            )?;
            if checked.meta.plan != current.meta.plan
                && let Some(plan) = &checked.meta.plan
            {
                state.writable_plan(plan)?;
            }
            state.check_tree(&checked.meta, current.meta.plan.as_deref())?;
            Ok(checked)
        })?;
    state.finish(batch);
    state.task_json(&updated.task, &row.file, &categories)
}

#[derive(Deserialize)]
pub(super) struct ClaimParams {
    id: String,
    by: String,
    /// Claim even while a task in `blocked_by` is open.
    #[serde(default)]
    force: bool,
}

pub(super) fn claim(state: &mut State, params: ClaimParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    let categories = categories(state)?;
    let at = now();
    let mut batch = Batch::default();
    let updated = state.write_task_checked(&mut batch, &row.file, &categories, |state, task| {
        let meta = &task.meta;
        if meta.claimed_by.as_deref() == Some(params.by.as_str()) {
            return Ok(task.clone());
        }
        if matches!(meta.status, Status::Done | Status::Dropped) {
            return Err(RpcError::new(
                TASK_CLOSED,
                format!("task {} is {}", meta.id, json!(meta.status)),
            ));
        }
        if let Some(slug) = &meta.plan {
            let plan = state.find_plan(slug)?;
            if plan.meta.status != plan::Status::InProgress {
                return Err(RpcError::new(
                    PLAN_NOT_IN_PROGRESS,
                    format!("plan {slug} is not in progress"),
                ));
            }
        }
        if !params.force {
            let blockers = state.open_blockers(meta)?;
            if !blockers.is_empty() {
                return Err(blocked_error(&meta.id, &blockers));
            }
        }
        if let Some(holder) = &meta.claimed_by {
            return Err(RpcError::new(
                ALREADY_CLAIMED,
                format!("task {} is claimed by {holder}", meta.id),
            ));
        }
        let mut task = task.clone();
        task.meta.claimed_by = Some(params.by.clone());
        task.meta.claimed_at = Some(at.clone());
        task.meta.status = Status::Doing;
        lock(&mut task.meta, Lockable::Status);
        Ok(task)
    })?;
    state.finish(batch);
    state.task_json(&updated.task, &row.file, &categories)
}

#[derive(Deserialize)]
pub(super) struct ReleaseParams {
    id: String,
    by: Option<String>,
}

pub(super) fn release(state: &mut State, params: ReleaseParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    let categories = categories(state)?;
    let task = Task::read(&row.file)?;
    let Some(holder) = &task.meta.claimed_by else {
        return state.task_json(&task, &row.file, &categories);
    };
    if let Some(by) = &params.by
        && by != holder
    {
        return Err(RpcError::new(
            ALREADY_CLAIMED,
            format!("task {} is claimed by {holder}, not {by}", task.meta.id),
        ));
    }

    let mut batch = Batch::default();
    let updated = state.write_task(&mut batch, &row.file, &categories, |task| {
        let mut task = task.clone();
        task.meta.claimed_by = None;
        task.meta.claimed_at = None;
        if task.meta.status == Status::Doing {
            task.meta.status = Status::Open;
            lock(&mut task.meta, Lockable::Status);
        }
        task
    })?;
    state.finish(batch);
    state.task_json(&updated.task, &row.file, &categories)
}

#[derive(Deserialize)]
pub(super) struct ReplyParams {
    id: String,
    author: String,
    body: String,
}

pub(super) fn reply(state: &mut State, params: ReplyParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    let categories = categories(state)?;
    let reply = Reply {
        author: params.author,
        at: now(),
        body: params.body,
    };
    let mut batch = Batch::default();
    let updated = state.write_task(&mut batch, &row.file, &categories, |task| {
        let mut task = task.clone();
        task.meta.replies.push(reply.clone());
        task
    })?;
    state.finish(batch);
    state.task_json(&updated.task, &row.file, &categories)
}

#[derive(Deserialize)]
pub(super) struct RequestParams {
    id: String,
    by: String,
    #[serde(default)]
    body: String,
}

pub(super) fn request(state: &mut State, params: RequestParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    let categories = categories(state)?;
    let request = Request {
        by: params.by,
        at: now(),
        body: params.body,
    };
    let mut batch = Batch::default();
    let updated = state.write_task(&mut batch, &row.file, &categories, |task| {
        let mut task = task.clone();
        task.meta.request = Some(request.clone());
        task
    })?;
    let value = state.task_json(&updated.task, &row.file, &categories)?;
    let worktree = updated.task.meta.worktree.as_deref();
    state.emit("task.requested", worktree, value.clone());
    state.finish(batch);
    Ok(value)
}

#[derive(Deserialize)]
pub(super) struct CommentParams {
    id: String,
    #[serde(flatten)]
    remark: Remark,
}

pub(super) fn comment(state: &mut State, params: CommentParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    let comment = state.new_comment(&row.clone().try_into()?, RESEARCH, params.remark)?;
    state.comment_on_task(&row, comment)
}

#[derive(Deserialize)]
pub(super) struct CommentDoneParams {
    id: String,
    comment: String,
}

pub(super) fn comment_done(
    state: &mut State,
    params: CommentDoneParams,
) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    state.clear_task_comment(&row, RESEARCH, &params.comment)
}

impl State {
    /// Stores `comment` on the task at `row` and announces it. Returns the Task.
    pub(super) fn comment_on_task(
        &mut self,
        row: &TaskRow,
        comment: Comment,
    ) -> Result<Value, RpcError> {
        let categories = categories(self)?;
        let mut batch = Batch::default();
        let updated = self.write_task(&mut batch, &row.file, &categories, |task| {
            let mut task = task.clone();
            task.meta.comments.push(comment.clone());
            task
        })?;
        let value = self.task_json(&updated.task, &row.file, &categories)?;
        let mut event = value.clone();
        event["comment"] = json!(comment);
        let worktree = updated.task.meta.worktree.as_deref();
        self.emit("task.commented", worktree, event);
        self.finish(batch);
        Ok(value)
    }

    /// Removes the comment `id` on the document `name` of the task at `row`. Returns the Task.
    pub(super) fn clear_task_comment(
        &mut self,
        row: &TaskRow,
        name: &str,
        id: &str,
    ) -> Result<Value, RpcError> {
        let categories = categories(self)?;
        let owner = row.clone().try_into()?;
        let mut batch = Batch::default();
        let updated = self.write_task_checked(&mut batch, &row.file, &categories, |_, task| {
            let mut task = task.clone();
            task.meta.comments = without_comment(&task.meta.comments, &owner, name, id)?;
            Ok(task)
        })?;
        self.finish(batch);
        self.task_json(&updated.task, &row.file, &categories)
    }
}

#[derive(Deserialize)]
pub(super) struct ResearchParams {
    id: String,
    #[serde(flatten)]
    section: Section,
}

pub(super) fn research(state: &mut State, params: ResearchParams) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    state.append_section(&row.clone().try_into()?, RESEARCH, params.section)?;
    state.task_with_research_json(&row)
}

#[derive(Deserialize)]
pub(super) struct ResearchEditParams {
    id: String,
    #[serde(flatten)]
    replacement: Replacement,
}

pub(super) fn research_edit(
    state: &mut State,
    params: ResearchEditParams,
) -> Result<Value, RpcError> {
    let row = state.writable_task(&params.id)?;
    state.replace_text(&row.clone().try_into()?, RESEARCH, &params.replacement)?;
    state.task_with_research_json(&row)
}

/// Each repo in `repos.toml` with its worktrees: `missing` when its path is not there, and the
/// git `error` when the path is not a repo.
pub(super) fn repo_list(state: &State) -> Result<Value, RpcError> {
    let mut entries = Vec::new();
    for repo in repos(state)?.repos {
        let missing = !repo.path.exists();
        let mut entry = json!({
            "name": repo.name,
            "path": repo.path,
            "description": repo.description,
            "worktrees": [],
            "missing": missing,
        });
        if !missing {
            match repo::worktrees(&repo.path) {
                Ok(worktrees) => entry["worktrees"] = json!(worktrees),
                Err(e) => entry["error"] = json!(e.to_string()),
            }
        }
        entries.push(entry);
    }
    Ok(json!(entries))
}

pub(super) fn category_list(state: &State) -> Result<Value, RpcError> {
    let categories = categories(state)?.categories;
    Ok(categories
        .iter()
        .map(|c| json!({"name": c.name, "description": c.description}))
        .collect())
}
