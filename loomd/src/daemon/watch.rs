//! The vault watcher: reindexes and announces note, task and plan files saved or deleted outside
//! loomd, announces documents, and takes in messages.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use serde::Serialize;

use super::documents::{Location, Owner, locate};
use super::plans::Batch;
use super::tasks::{active, categories};
use super::{RpcError, Shared, State};
use crate::categories::Categories;
use crate::index::{self, Kind};
use crate::note::Note;
use crate::plan::Plan;
use crate::task::{self, Lockable, Task, TriageBy};

/// How long the vault must be quiet before a batch of events is handled, so an in-place save
/// seen half-written is read again once it is whole.
const SETTLE: Duration = Duration::from_millis(100);

/// The vault directories the watcher covers, each recursively.
pub(super) const DIRS: [&str; 7] = [
    "notes",
    "tasks",
    "plans",
    "messages",
    "archive",
    "research",
    "documents",
];

/// Watches the vault's [`DIRS`] until the returned watcher is dropped.
pub(super) fn spawn(shared: Arc<Shared>, vault: &Path) -> notify::Result<RecommendedWatcher> {
    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(tx)?;
    for dir in DIRS {
        watcher.watch(&vault.join(dir), RecursiveMode::Recursive)?;
    }
    let vault = vault.to_owned();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut dirty = BTreeSet::new();
            collect(&vault, first, &mut dirty);
            while let Ok(more) = rx.recv_timeout(SETTLE) {
                collect(&vault, more, &mut dirty);
            }
            // A refused repos.toml is logged, and leaves the names of the last good one.
            let _ = shared.names.refresh();
            let mut state = shared.lock();
            for file in dirty {
                handle(&mut state, &file);
            }
        }
    });
    Ok(watcher)
}

/// Adds the vault files an event touches to `dirty`. A new directory adds every file in it, since
/// files written straight after a mkdir can land before its watch does.
fn collect(vault: &Path, event: notify::Result<notify::Event>, dirty: &mut BTreeSet<PathBuf>) {
    let event = match event {
        Ok(event) => event,
        Err(e) => return eprintln!("loomd: watcher: {e}"),
    };
    // Reads and metadata changes don't change a file, and loomd's own reads would loop.
    match event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => {}
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_)) => return,
        _ => {}
    }
    for path in event.paths {
        if path.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            dirty.extend(
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| watched(vault, p)),
            );
        } else if watched(vault, &path) {
            dirty.insert(path);
        }
    }
}

fn watched(vault: &Path, file: &Path) -> bool {
    index::kind(vault, file).is_some() || locate(vault, file).is_some()
}

fn handle(state: &mut State, file: &Path) {
    let result = match state.index.kind(file) {
        Some(Kind::Note) => handle_note(state, file).map_err(RpcError::from),
        Some(Kind::Task { archived }) => handle_task(state, file, archived),
        Some(Kind::Plan { .. }) => handle_plan(state, file),
        Some(Kind::Message { .. }) => state.message_saved(file),
        None => handle_document(state, file),
    };
    if let Err(e) = result {
        eprintln!("loomd: {}: {}", file.display(), e.message);
    }
}

fn handle_note(state: &mut State, file: &Path) -> Result<(), index::Error> {
    if !file.exists() {
        if let Some(entry) = state.index.by_file(file)? {
            state.index.remove(file)?;
            state.seen.remove(file);
            state.emit_changed(&entry.id, file, &entry.worktree, true);
        }
        return Ok(());
    }
    let note = match Note::read(file) {
        Ok(note) => note,
        Err(e) => {
            state.seen.remove(file);
            let _ = state.index.upsert(file);
            eprintln!("loomd: skipped {}: {e}", file.display());
            return Ok(());
        }
    };
    if state.seen.get(file) == Some(&note) {
        return Ok(());
    }
    let known = state.index.by_file(file)?.is_some();
    state.index.upsert(file)?;
    state.seen.insert(file.to_owned(), note.clone());
    if known {
        state.emit_changed(&note.meta.id, file, &note.meta.repo.worktree, false);
    } else {
        state.emit_added(&note, file);
    }
    Ok(())
}

fn handle_task(state: &mut State, file: &Path, archived: bool) -> Result<(), RpcError> {
    let categories = categories(state).unwrap_or_else(|e| {
        eprintln!("loomd: {}", e.message);
        Categories::default()
    });
    let mut batch = Batch::default();
    if !file.exists() {
        if let Some(row) = state.index.task_by_file(file)? {
            if let Some(plan) = &row.meta.plan {
                batch.touch(state, plan)?.mark("steps");
            }
            state.index.remove(file)?;
            state.emit_task_changed(&row.meta, file, vec![], Some("deleted"))?;
            state.seen_tasks.remove(file);
            if active(&row.meta) {
                state.emit_unblocked(&row.meta.id)?;
            }
        }
        state.finish(batch);
        return Ok(());
    }
    let task = match Task::read(file) {
        Ok(task) => task,
        Err(e) => {
            state.seen_tasks.remove(file);
            let _ = state.index.upsert(file);
            eprintln!("loomd: skipped {}: {e}", file.display());
            return Ok(());
        }
    };
    if state.seen_tasks.get(file) == Some(&task) {
        return Ok(());
    }
    let before = state.seen_tasks.get(file).cloned();
    let task = match &before {
        Some(before) if !archived => lock_hand_edits(file, before, task)?,
        _ => task,
    };
    let changed = before.as_ref().map_or_else(Vec::new, |before| {
        changed_fields(&before.meta, &task.meta, before.body != task.body)
    });
    state.task_written(
        &mut batch,
        file,
        before.as_ref(),
        &task,
        changed,
        &categories,
    )?;
    state.finish(batch);
    Ok(())
}

/// Adds to `locked` the fields a hand edit took from the source: a changed `status`, and a
/// `category` changed with a `triage.by` of `claude` or `person`.
fn lock_hand_edits(file: &Path, before: &Task, task: Task) -> Result<Task, RpcError> {
    let mut lock = Vec::new();
    if task.meta.status != before.meta.status {
        lock.push(Lockable::Status);
    }
    let by_hand = task
        .meta
        .triage
        .is_some_and(|t| matches!(t.by, TriageBy::Claude | TriageBy::Person));
    if task.meta.category != before.meta.category && task.meta.category.is_some() && by_hand {
        lock.push(Lockable::Category);
    }
    lock.retain(|field| !task.is_locked(*field));
    if lock.is_empty() {
        return Ok(task);
    }
    let updated = task::update(file, |task| {
        let mut task = task.clone();
        for field in &lock {
            if !task.is_locked(*field) {
                task.meta.locked.push(*field);
            }
        }
        task
    })?;
    Ok(updated.task)
}

fn handle_plan(state: &mut State, file: &Path) -> Result<(), RpcError> {
    if !file.exists() {
        if let Some(row) = state.index.plan_by_file(file)? {
            state.plan_deleted(&row)?;
        }
        return Ok(());
    }
    let plan = match Plan::read(file) {
        Ok(plan) => plan,
        Err(e) => {
            state.seen_plans.remove(file);
            let _ = state.index.upsert(file);
            eprintln!("loomd: skipped {}: {e}", file.display());
            return Ok(());
        }
    };
    if state.seen_plans.get(file) == Some(&plan) {
        return Ok(());
    }
    let before = state.seen_plans.get(file).cloned();
    state.plan_saved(file, before.as_ref(), &plan)
}

/// Announces a document saved or deleted outside loomd as a change to its owner.
fn handle_document(state: &mut State, file: &Path) -> Result<(), RpcError> {
    let Some(location) = locate(&state.vault, file) else {
        return Ok(());
    };
    let text = std::fs::read_to_string(file).ok();
    if state.seen_documents.get(file) == text.as_ref() {
        return Ok(());
    }
    match text {
        Some(text) => state.seen_documents.insert(file.to_owned(), text),
        None => state.seen_documents.remove(file),
    };
    let (owner, name) = match location {
        Location::Task { id, name } => (state.find_task(id).and_then(Owner::try_from), name),
        Location::Plan { slug, name } => (state.find_plan(slug).and_then(Owner::try_from), name),
    };
    if let Ok(owner) = owner {
        state.emit_document_changed(&owner, name)?;
    }
    Ok(())
}

/// The names of the top-level fields that differ between two frontmatters, in the order `after`
/// serializes them, then `body` when it changed.
pub(super) fn changed_fields<M: Serialize>(
    before: &M,
    after: &M,
    body_changed: bool,
) -> Vec<String> {
    let mapping = |meta: &M| match serde_yaml::to_value(meta) {
        Ok(serde_yaml::Value::Mapping(fields)) => fields,
        _ => unreachable!("frontmatter serializes to a mapping"),
    };
    let before = mapping(before);
    let mut changed: Vec<String> = mapping(after)
        .into_iter()
        .filter(|(key, value)| before.get(key) != Some(value))
        .filter_map(|(key, _)| key.as_str().map(str::to_owned))
        .collect();
    if body_changed {
        changed.push("body".to_owned());
    }
    changed
}
