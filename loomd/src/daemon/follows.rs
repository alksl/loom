//! `follow.*`: what a label set follows, which outlives the sessions that hold it, and what it
//! missed while none did. The files in `follows/` are read once, at start.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Value, json};

use super::labels::Holder;
use super::names::Names;
use super::tasks::invalid;
use super::{RpcError, State, canonical, next_id, now, now_to_the_millisecond};
use crate::follow::{self, Follows, Reader, Stream};
use crate::follow_set::FollowSet;
use crate::kept::{Change, Kept};
use crate::labels::Labels;
use crate::note;

/// A label set's record, the file it is in, and what the set missed.
pub(super) struct Stored {
    file: PathBuf,
    set: FollowSet,
    kept: Kept,
    /// The connection that was sent what is kept, which nobody else is while it holds the set.
    handed_to: Option<usize>,
    /// Who left the set free, unless that was before loomd started.
    left_by: Option<String>,
}

impl Stored {
    fn read(file: PathBuf) -> note::Result<Stored> {
        let mut set = FollowSet::read(&file)?;
        let kept = Kept::read(file.with_extension("jsonl"))?;
        // It was held when loomd ended, and nobody can hold it yet.
        if set.free_since.is_none() {
            set.free_since = Some(now_to_the_millisecond());
            set.write(&file)?;
        }
        Ok(Stored {
            file,
            set,
            kept,
            handed_to: None,
            left_by: None,
        })
    }

    /// Deletes both files, the record last, so that what is left after a failure is tried again.
    fn remove(&self) -> std::io::Result<()> {
        for file in [self.file.with_extension("jsonl"), self.file.clone()] {
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Writes the record, where a failure is logged: it is of loomd's own doing, and must not fail
    /// the request it comes with.
    fn save(&self) {
        if let Err(e) = self.set.write(&self.file) {
            eprintln!("loomd: {}: {e}", self.file.display());
        }
    }
}

/// Every record in the vault's `follows/`, of sets that are all free. A file that does not parse,
/// or is a second one for its set, is logged and left alone.
pub(super) fn load(vault: &Path) -> std::io::Result<Vec<Stored>> {
    let entries = std::fs::read_dir(vault.join("follows"))?;
    let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    files.retain(|file| file.extension().is_some_and(|extension| extension == "md"));
    files.sort();
    let mut stored: Vec<Stored> = Vec::new();
    for file in files {
        match Stored::read(file.clone()) {
            Ok(read) if stored.iter().any(|s| s.set.labels == read.set.labels) => {
                eprintln!(
                    "loomd: skipped {}: a second file for its labels",
                    file.display()
                );
            }
            Ok(read) => stored.push(read),
            Err(e) => eprintln!("loomd: skipped {}: {e}", file.display()),
        }
    }
    Ok(stored)
}

/// Fails unless `follows` names something, and only worktrees given by their absolute path.
fn check(follows: &Follows) -> Result<(), RpcError> {
    if follows.is_empty() {
        return Err(invalid("name a worktree or a task stream"));
    }
    match follows.worktrees.iter().find(|path| !path.is_absolute()) {
        Some(path) => Err(invalid(format!(
            "worktree must be an absolute path: {}",
            path.display()
        ))),
        None => Ok(()),
    }
}

pub(super) fn add(state: &mut State, conn: usize, more: Follows) -> Result<Value, RpcError> {
    check(&more)?;
    state.change_follows(conn, |follows, names| {
        let mut more = more;
        // One that is stored under an old name of the repo is there already.
        let followed = named(&follows.tasks, names);
        more.tasks.retain(|stream| !followed.contains(stream));
        follows.add(more);
    })
}

pub(super) fn remove(state: &mut State, conn: usize, less: Follows) -> Result<Value, RpcError> {
    check(&less)?;
    state.change_follows(conn, |follows, names| {
        follows.remove(&less);
        let is_left = |stream: &Stream| !less.tasks.contains(&stream_named(stream, names));
        follows.tasks.retain(is_left);
    })
}

/// `stream`, a repo's by what that goes by now.
fn stream_named(stream: &Stream, names: &Names) -> Stream {
    match stream {
        Stream::Repo(repo) => Stream::repo(&names.resolve(repo)),
        stream => stream.clone(),
    }
}

fn named(streams: &BTreeSet<Stream>, names: &Names) -> BTreeSet<Stream> {
    let streams = streams.iter();
    streams.map(|stream| stream_named(stream, names)).collect()
}

/// `set` as a client is told of it, each repo by what it goes by now.
fn told(set: &FollowSet, names: &Names) -> Value {
    let mut set = set.clone();
    set.follows.tasks = named(&set.follows.tasks, names);
    set.told()
}

#[derive(Deserialize)]
pub(super) struct PushedParams {
    labels: Labels,
    ids: Vec<String>,
    #[serde(default)]
    dropped: u64,
}

/// Forgets kept changes that a session was pushed. The set may be held by another by now, or have no
/// record.
pub(super) fn pushed(state: &mut State, params: PushedParams) -> Result<Value, RpcError> {
    if let Some(stored) = state.stored(&params.labels) {
        stored.kept.forget(&params.ids, params.dropped)?;
    }
    Ok(Value::Null)
}

impl State {
    fn stored(&mut self, labels: &Labels) -> Option<&mut Stored> {
        self.follows.iter_mut().find(|s| s.set.labels == *labels)
    }

    /// Lets go of every set that has expired by `now`, with what it missed.
    pub(super) fn let_go_of_expired(&mut self, now: SystemTime) {
        self.follows.retain(|stored| {
            if !stored.set.is_expired(now) {
                return true;
            }
            let removed = stored.remove();
            if let Err(e) = &removed {
                eprintln!("loomd: {}: not deleted: {e}", stored.file.display());
            }
            removed.is_err()
        });
    }

    /// Ends every set's follow of the plan `slug`, which is archived, and tells who holds one.
    pub(super) fn end_plan_follows(&mut self, slug: &str) {
        let plan = Stream::Plan(slug.to_owned());
        let mut ended = Vec::new();
        for stored in &mut self.follows {
            if stored.set.follows.tasks.remove(&plan) {
                stored.save();
                ended.push(stored.set.clone());
            }
        }
        for set in ended {
            let told = told(&set, &self.names);
            self.emit_to(&self.holding(&set.labels), "follows.changed", told);
        }
    }

    /// Records that a session in `dir` now holds `labels`, giving a set that had none its record.
    pub(super) fn mark_held(&mut self, labels: &Labels, dir: Option<&Path>) {
        let dir = dir.map(canonical);
        if self.stored(labels).is_none() {
            let name = format!("{}.md", self.next_id());
            let file = self.vault.join("follows").join(name);
            let kept = Kept::new(file.with_extension("jsonl"));
            let mut set = FollowSet::new(labels.clone());
            set.dirs.extend(dir);
            let stored = Stored {
                file,
                set,
                kept,
                handed_to: None,
                left_by: None,
            };
            stored.save();
            self.follows.push(stored);
            return;
        }
        let stored = self.stored(labels).expect("the set has a record");
        let was_free = stored.set.free_since.take().is_some();
        if was_free {
            stored.set.dirs.clear();
        }
        let is_new = dir.is_some_and(|dir| stored.set.dirs.insert(dir));
        if was_free || is_new {
            stored.save();
        }
    }

    /// Since when nobody holds `labels`, when the last to leave them was not `by`.
    pub(super) fn left_by_another(&self, labels: &Labels, by: &str) -> Option<String> {
        let stored = self.follows.iter().find(|s| s.set.labels == *labels)?;
        let another = stored.left_by.as_ref().is_some_and(|last| last != by);
        stored.set.free_since.clone().filter(|_| another)
    }

    /// Records that the set `freed` held is free, unless another session holds it.
    pub(super) fn mark_free(&mut self, freed: &Holder) {
        if self.is_held(&freed.labels) {
            return;
        }
        if let Some(stored) = self.stored(&freed.labels) {
            stored.left_by = Some(freed.by.clone());
            stored.set.free_since = Some(now_to_the_millisecond());
            stored.save();
        }
    }

    /// Keeps, for each set nobody holds, what a session holding it would be pushed for an event. A
    /// failure is logged, and fails nothing else.
    pub(super) fn keep_for_absent(&mut self, method: &str, params: &Value) {
        for stored in &mut self.follows {
            if stored.set.free_since.is_none() {
                continue;
            }
            let dirs: Vec<PathBuf> = stored.set.dirs.iter().cloned().collect();
            let reader = Reader {
                follows: &stored.set.follows,
                dirs: &dirs,
                session: None,
            };
            let pushes = follow::pushes(method, params, &reader);
            if pushes.is_empty() {
                continue;
            }
            let changes = pushes.iter();
            let changes = changes.map(|push| Change::new(next_id(&mut self.ids), now(), push));
            if let Err(e) = stored.kept.keep(changes.collect()) {
                let file = stored.file.with_extension("jsonl");
                eprintln!("loomd: {}: a change was not kept: {e}", file.display());
            }
        }
    }

    /// Sends `conn` what the set it just took follows.
    pub(super) fn hand_over_follows(&mut self, conn: usize) {
        let Some(labels) = self.holder(conn).map(|holder| holder.labels.clone()) else {
            return;
        };
        let names = Arc::clone(&self.names);
        let Some(stored) = self.stored(&labels) else {
            return;
        };
        let told = told(&stored.set, &names);
        self.emit_to(&[conn], "follows.changed", told);
    }

    /// Sends `conn` what the set it holds missed, unless another holder was sent it or `conn` hears
    /// no events. It stays kept until its push is reported.
    pub(super) fn hand_over_missed(&mut self, conn: usize) {
        let Some(labels) = self.holder(conn).map(|holder| holder.labels.clone()) else {
            return;
        };
        if !self.subscribers.iter().any(|s| s.conn == conn) {
            return;
        }
        let Some(stored) = self.stored(&labels) else {
            return;
        };
        if stored.kept.is_empty() || stored.handed_to.is_some() {
            return;
        }
        stored.handed_to = Some(conn);
        let mut params = stored.kept.told();
        params["labels"] = json!(labels);
        self.emit_to(&[conn], "follows.missed", params);
    }

    /// Sends what `labels` missed to the next session holding them, when `conn`, which no longer
    /// does, was sent it and has not reported all of it pushed.
    pub(super) fn hand_on_missed(&mut self, conn: usize, labels: &Labels) {
        let Some(stored) = self.stored(labels) else {
            return;
        };
        if stored.handed_to.take_if(|to| *to == conn).is_none() {
            return;
        }
        for conn in self.holding(labels) {
            self.hand_over_missed(conn);
        }
    }

    /// The connections holding exactly `labels`, in the order they took them.
    fn holding(&self, labels: &Labels) -> Vec<usize> {
        let holders = self.holders.iter();
        holders
            .filter(|holder| holder.labels == *labels)
            .map(|holder| holder.conn)
            .collect()
    }

    /// Tells `conn`, which no longer holds the set it held, that it follows nothing through one.
    pub(super) fn end_follows(&mut self, conn: usize) {
        let nothing = FollowSet::new(Labels::default()).told();
        self.emit_to(&[conn], "follows.changed", nothing);
    }

    /// Makes `edit` to what the set `conn` holds follows, on disk before it counts, and sends the
    /// result to every session holding the set.
    fn change_follows(
        &mut self,
        conn: usize,
        edit: impl FnOnce(&mut Follows, &Names),
    ) -> Result<Value, RpcError> {
        let labels = self.receiver(conn)?.labels.clone();
        let names = Arc::clone(&self.names);
        let stored = self.stored(&labels).expect("a held set has a record");
        let mut set = stored.set.clone();
        edit(&mut set.follows, &names);
        let told = told(&set, &names);
        if stored.set == set {
            return Ok(told);
        }
        set.write(&stored.file)?;
        stored.set = set;
        self.emit_to(&self.holding(&labels), "follows.changed", told.clone());
        Ok(told)
    }
}
