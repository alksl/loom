//! The vault watcher: reindexes and announces note files saved or deleted outside loomd.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

use super::{Shared, State};
use crate::note::Note;

/// How long the vault must be quiet before a batch of events is handled, so an in-place save
/// seen half-written is read again once it is whole.
const SETTLE: Duration = Duration::from_millis(100);

/// Watches `notes` until the returned watcher is dropped.
pub(super) fn spawn(shared: Arc<Shared>, notes: &Path) -> notify::Result<RecommendedWatcher> {
    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(tx)?;
    watcher.watch(notes, RecursiveMode::Recursive)?;
    let notes = notes.to_owned();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut dirty = BTreeSet::new();
            collect(&notes, first, &mut dirty);
            while let Ok(more) = rx.recv_timeout(SETTLE) {
                collect(&notes, more, &mut dirty);
            }
            let mut state = shared.lock();
            for file in dirty {
                handle(&mut state, &file);
            }
        }
    });
    Ok(watcher)
}

/// Adds the note files an event touches to `dirty`. A new repo directory adds every note in it,
/// since files written straight after a mkdir can land before its watch does.
fn collect(notes: &Path, event: notify::Result<notify::Event>, dirty: &mut BTreeSet<PathBuf>) {
    let event = match event {
        Ok(event) => event,
        Err(e) => return eprintln!("loomd: watcher: {e}"),
    };
    // Reads and metadata changes don't change a note, and loomd's own reads would loop.
    match event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => {}
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_)) => return,
        _ => {}
    }
    for path in event.paths {
        if path.parent() == Some(notes) && path.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            dirty.extend(
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| is_note(notes, p)),
            );
        } else if is_note(notes, &path) {
            dirty.insert(path);
        }
    }
}

/// `notes/<repo-slug>/*.md`, the only files the vault indexes.
fn is_note(notes: &Path, path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "md")
        && path.parent().and_then(Path::parent) == Some(notes)
}

fn handle(state: &mut State, file: &Path) {
    if let Err(e) = try_handle(state, file) {
        eprintln!("loomd: {}: {e}", file.display());
    }
}

fn try_handle(state: &mut State, file: &Path) -> Result<(), crate::index::Error> {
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
