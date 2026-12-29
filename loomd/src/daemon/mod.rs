//! loomd: serves the vault and its index over a unix socket, as NDJSON JSON-RPC 2.0.
//!
//! `PROTOCOL.md` at the repo root documents every method and event. Each connection gets a reader
//! thread and a writer thread; all state sits behind one lock, which the watcher takes too.

mod documents;
mod follows;
mod labels;
mod messages;
pub mod names;
mod plans;
pub mod repo;
mod tasks;
mod watch;
mod worktree;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use self::names::Names;
use crate::index::{self, Entry, Filter, Index};
use crate::message::Message;
use crate::note::{self, Anchor, Frontmatter, Note, Reply, Repo, Status};
use crate::plan::Plan;
use crate::task::Task;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Index(#[from] index::Error),
    #[error("watching the vault: {0}")]
    Watch(#[from] notify::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub struct Config {
    /// The vault: the directory holding `notes/`, `tasks/`, `plans/`, `messages/`, `follows/` and
    /// `archive/`.
    pub vault: PathBuf,
    pub db: PathBuf,
}

/// Indexes the vault, then answers connections on `listener` until the process ends.
pub fn serve(listener: UnixListener, config: &Config) -> Result<(), Error> {
    let vault = std::path::absolute(&config.vault)?;
    for dir in watch::DIRS.iter().chain(&[
        "follows",
        "documents/tasks",
        "documents/plans",
        "archive/tasks",
        "archive/plans",
        "archive/messages",
        "archive/research",
        "docs",
    ]) {
        std::fs::create_dir_all(vault.join(dir))?;
    }
    let state = State {
        index: Index::open(&vault, &config.db)?,
        vault: vault.clone(),
        names: Arc::default(),
        started: SystemTime::now(),
        seen: HashMap::new(),
        seen_tasks: HashMap::new(),
        seen_plans: HashMap::new(),
        seen_messages: HashMap::new(),
        seen_documents: HashMap::new(),
        ids: ulid::Generator::new(),
        subscribers: Vec::new(),
        holders: Vec::new(),
        follows: follows::load(&vault)?,
    };
    let shared = Arc::new(Shared {
        state: Mutex::new(state),
        names: names::Reader::new(&vault),
    });
    // A refused repos.toml is logged, and keeps loomd from nothing but the names in it.
    let _ = shared.names.refresh();
    // Watch before syncing, so a save made during the sync is not missed.
    let _watcher = watch::spawn(Arc::clone(&shared), &vault)?;
    {
        let mut state = shared.lock();
        let report = state.index.sync()?;
        for skipped in &report.skipped {
            eprintln!("loomd: skipped {skipped}");
        }
        state.load_seen()?;
        state.started = SystemTime::now();
        state.finish_archiving()?;
        state.sweep(SystemTime::now());
    }
    let sweeping = Arc::clone(&shared);
    std::thread::spawn(move || sweep(&sweeping));

    for (conn, stream) in listener.incoming().enumerate() {
        match stream {
            Ok(stream) => {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || connection(&shared, stream, conn));
            }
            Err(e) => eprintln!("loomd: accept: {e}"),
        }
    }
    Ok(())
}

/// How often loomd looks for what is kept for 30 days and no longer.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

fn sweep(shared: &Shared) {
    loop {
        std::thread::sleep(SWEEP_EVERY);
        shared.lock().sweep(SystemTime::now());
    }
}

struct Shared {
    state: Mutex<State>,
    names: names::Reader,
}

impl Shared {
    /// The state, with the repos' names as last read, which stay the same while it is locked.
    fn lock(&self) -> MutexGuard<'_, State> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.names = self.names.current();
        state
    }
}

struct State {
    vault: PathBuf,
    names: Arc<Names>,
    /// From when on loomd knows of every change to the vault, to the millisecond.
    started: SystemTime,
    index: Index,
    /// The note each file held when loomd last wrote or announced it. A watcher event for a file
    /// that still parses to the same note is loomd's own write, or a repeat, and stays quiet.
    seen: HashMap<PathBuf, Note>,
    /// As `seen`, for task files. Loaded at start, so a hand edit can name the fields it changed.
    seen_tasks: HashMap<PathBuf, Task>,
    seen_plans: HashMap<PathBuf, Plan>,
    seen_messages: HashMap<PathBuf, Message>,
    /// The text of each document loomd wrote or announced, so its own append stays quiet.
    seen_documents: HashMap<PathBuf, String>,
    /// Monotonic, so tasks created in one request sort in the order they were made.
    ids: ulid::Generator,
    subscribers: Vec<Subscriber>,
    /// In the order they took their labels, at most one for a connection.
    holders: Vec<labels::Holder>,
    /// What label sets follow and missed, each set once, as its files have it.
    follows: Vec<follows::Stored>,
}

fn next_id(ids: &mut ulid::Generator) -> String {
    match ids.generate() {
        Ok(id) => id,
        Err(overflow) => overflow.commit_overflow_increment(),
    }
    .to_string()
}

struct Subscriber {
    conn: usize,
    /// Events go only to notes and tasks whose worktree contains this; `None` takes every event.
    cwd: Option<PathBuf>,
    tx: Sender<String>,
}

impl State {
    /// Deletes the archived messages and the free label sets that have expired by `now`.
    fn sweep(&mut self, now: SystemTime) {
        self.delete_expired(now);
        self.let_go_of_expired(now);
    }

    /// Sends an event to every subscriber whose cwd is inside `worktree`, and to every subscriber
    /// without a cwd. An event without a worktree reaches only the latter.
    /// What it says to a label set that nobody holds is kept.
    fn emit(&mut self, method: &str, worktree: Option<&str>, mut params: Value) {
        self.name_event(&mut params);
        self.keep_for_absent(method, &params);
        let line = event_line(method, params);
        let worktree = worktree.map(Path::new);
        self.subscribers
            .retain(|subscriber| match (&subscriber.cwd, worktree) {
                (Some(cwd), Some(worktree)) if !cwd.starts_with(worktree) => true,
                (Some(_), None) => true,
                _ => subscriber.tx.send(line.clone()).is_ok(),
            });
    }

    /// Has an event about a task say what its repo goes by, and the other names of a listed one,
    /// which a client may follow it by.
    fn name_event(&self, params: &mut Value) {
        self.names.name_in(params);
        let Some(repo) = params["repo"].as_str() else {
            return;
        };
        let others = self.names.others(repo);
        if !others.is_empty() {
            params["repo_names"] = json!(others);
        }
    }

    /// Sends an event to those of `conns` that subscribed, whatever their cwd, and to nobody else.
    fn emit_to(&mut self, conns: &[usize], method: &str, params: Value) {
        let line = event_line(method, params);
        self.subscribers.retain(|subscriber| {
            !conns.contains(&subscriber.conn) || subscriber.tx.send(line.clone()).is_ok()
        });
    }

    /// Sends `note.added` with the open and doing plan steps that point at the note's worktree.
    fn emit_added(&mut self, note: &Note, file: &Path) {
        let worktree = note.meta.repo.worktree.clone();
        let mut params = note_json(note, file);
        params["steps"] = self.steps_at(Path::new(&worktree)).unwrap_or_else(|e| {
            eprintln!("loomd: {}: its steps: {}", file.display(), e.message);
            json!([])
        });
        self.emit("note.added", Some(&worktree), params);
    }

    fn emit_changed(&mut self, id: &str, file: &Path, worktree: &str, deleted: bool) {
        let mut params = json!({"id": id, "file": file, "worktree": worktree});
        if deleted {
            params["deleted"] = json!(true);
        }
        self.emit("note.changed", Some(worktree), params);
    }

    /// Reads every indexed task, plan and message file, and every live document, into the `seen`
    /// map of its kind.
    fn load_seen(&mut self) -> Result<(), index::Error> {
        self.seen_tasks.clear();
        for row in self.index.tasks()? {
            if let Ok(task) = Task::read(&row.file) {
                self.seen_tasks.insert(row.file, task);
            }
        }
        self.seen_plans.clear();
        for row in self.index.plans()? {
            if let Ok(plan) = Plan::read(&row.file) {
                self.seen_plans.insert(row.file, plan);
            }
        }
        self.seen_messages.clear();
        for row in self.index.messages()? {
            if let Ok(message) = Message::read(&row.file) {
                self.seen_messages.insert(row.file, message);
            }
        }
        self.seen_documents.clear();
        for file in documents::live_files(&self.vault) {
            if let Ok(text) = std::fs::read_to_string(&file) {
                self.seen_documents.insert(file, text);
            }
        }
        Ok(())
    }

    fn next_id(&mut self) -> String {
        next_id(&mut self.ids)
    }

    /// Rewrites the owned fields of `file`, then indexes and announces the result.
    fn write_owned(&mut self, file: &Path, owned: &note::Owned) -> Result<Note, RpcError> {
        let note = note::write_owned(file, owned)?;
        self.seen.insert(file.to_owned(), note.clone());
        self.index.upsert(file)?;
        self.emit_changed(&note.meta.id, file, &note.meta.repo.worktree, false);
        Ok(note)
    }

    /// The one indexed file whose note has `id`.
    fn find(&self, id: &str) -> Result<Entry, RpcError> {
        let mut entries = self.index.by_id(id)?;
        match entries.len() {
            0 => Err(RpcError::new(NOT_FOUND, format!("no note has id {id}"))),
            1 => Ok(entries.remove(0)),
            _ => {
                let files: Vec<_> = entries
                    .iter()
                    .map(|e| e.file.display().to_string())
                    .collect();
                Err(RpcError::new(
                    DUPLICATE_ID,
                    format!(
                        "note id {id} is in more than one file: {}",
                        files.join(", ")
                    ),
                ))
            }
        }
    }
}

/// An event as a line to send, stamped with the current time.
fn event_line(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": params, "at": now()}).to_string()
}

/// Reads requests line by line and answers each in order. Events for this connection's
/// subscription share the writer, so a client sees an event before the response that caused it.
fn connection(shared: &Shared, stream: UnixStream, conn: usize) {
    let open = Open { shared, conn };
    let (tx, rx) = mpsc::channel::<String>();
    let writer = match stream.try_clone() {
        Ok(mut out) => std::thread::spawn(move || {
            for line in rx {
                if out.write_all(format!("{line}\n").as_bytes()).is_err() {
                    break;
                }
            }
        }),
        Err(e) => return eprintln!("loomd: connection: {e}"),
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = respond(shared, conn, &tx, &line)
            && tx.send(response).is_err()
        {
            break;
        }
    }
    // Before the join, since a subscription keeps the writer going.
    drop(open);
    drop(tx);
    let _ = writer.join();
}

/// What loomd holds for a connection while it is open. Dropping it frees that, on a panic too.
struct Open<'a> {
    shared: &'a Shared,
    conn: usize,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.subscribers.retain(|s| s.conn != self.conn);
        state.free_labels(self.conn);
    }
}

/// The response line to one request line, or `None` for a notification (a request without an
/// `id`).
fn respond(shared: &Shared, conn: usize, tx: &Sender<String>, line: &str) -> Option<String> {
    let request: Value = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(e) => return Some(error_response(Value::Null, RpcError::new(PARSE_ERROR, e))),
    };
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str);
    let result = match method {
        Some(method) if request["jsonrpc"] == "2.0" => {
            let params = request.get("params").cloned().unwrap_or(json!({}));
            call(shared, conn, tx, method, params)
        }
        _ => Err(RpcError::new(
            INVALID_REQUEST,
            "a request needs \"jsonrpc\": \"2.0\" and a \"method\"",
        )),
    };
    let id = id?;
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        Err(error) => error_response(id, error),
    })
}

fn error_response(id: Value, error: RpcError) -> String {
    let mut body = json!({"code": error.code, "message": error.message});
    if let Some(data) = error.data {
        body["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": body}).to_string()
}

fn call(
    shared: &Shared,
    conn: usize,
    tx: &Sender<String>,
    method: &str,
    mut params: Value,
) -> Result<Value, RpcError> {
    let read = shared.names.refresh();
    let names = shared.names.current();
    if method == "repo.get" {
        return names::get(&names, read, parse(params)?);
    }
    name_repos(&names, read, &mut params)?;
    match method {
        "note.add" => add(&mut shared.lock(), parse(params)?),
        "note.list" => list(&shared.lock(), parse(params)?),
        "note.get" => get(&shared.lock(), parse(params)?),
        "note.rm" => rm(&mut shared.lock(), parse(params)?),
        "note.reply" => reply(&mut shared.lock(), parse(params)?),
        "note.set_status" => set_status(&mut shared.lock(), parse(params)?),
        "note.refresh" => refresh(&mut shared.lock(), parse(params)?),
        "subscribe" => subscribe(&mut shared.lock(), conn, tx, parse(params)?),
        "labels.take" => labels::take(&mut shared.lock(), conn, parse(params)?),
        "labels.release" => Ok(labels::release(&mut shared.lock(), conn)),
        "labels.list" => labels::list(&shared.lock(), parse(params)?),
        "follow.add" => follows::add(&mut shared.lock(), conn, parse(params)?),
        "follow.remove" => follows::remove(&mut shared.lock(), conn, parse(params)?),
        "follow.pushed" => follows::pushed(&mut shared.lock(), parse(params)?),
        "message.get" => messages::get(&shared.lock(), parse(params)?),
        "message.list" => messages::list(&shared.lock(), conn, parse(params)?),
        "message.pushed" => messages::pushed(&mut shared.lock(), parse(params)?),
        "message.read" => messages::read(&mut shared.lock(), conn, parse(params)?),
        "message.reply" => messages::reply(&mut shared.lock(), conn, parse(params)?),
        "message.send" => messages::send(&mut shared.lock(), conn, parse(params)?),
        "index.rebuild" => rebuild(&mut shared.lock()),
        "task.add" => tasks::add(&mut shared.lock(), parse(params)?),
        "task.upsert" => tasks::upsert(&mut shared.lock(), parse(params)?),
        "task.get" => tasks::get(&shared.lock(), parse(params)?),
        "task.list" => tasks::list(&shared.lock(), parse(params)?),
        "task.set" => tasks::set(&mut shared.lock(), parse(params)?),
        "task.claim" => tasks::claim(&mut shared.lock(), parse(params)?),
        "task.release" => tasks::release(&mut shared.lock(), parse(params)?),
        "task.reply" => tasks::reply(&mut shared.lock(), parse(params)?),
        "task.research" => tasks::research(&mut shared.lock(), parse(params)?),
        "task.research_edit" => tasks::research_edit(&mut shared.lock(), parse(params)?),
        "task.request" => tasks::request(&mut shared.lock(), parse(params)?),
        "task.comment" => tasks::comment(&mut shared.lock(), parse(params)?),
        "task.comment_done" => tasks::comment_done(&mut shared.lock(), parse(params)?),
        "document.append" => documents::append(&mut shared.lock(), parse(params)?),
        "document.edit" => documents::edit(&mut shared.lock(), parse(params)?),
        "document.get" => documents::get(&shared.lock(), parse(params)?),
        "document.comment" => documents::comment(&mut shared.lock(), parse(params)?),
        "document.comment_done" => documents::comment_done(&mut shared.lock(), parse(params)?),
        "category.list" => tasks::category_list(&shared.lock()),
        "repo.list" => tasks::repo_list(&shared.lock()),
        "worktree.get" => worktree::get(shared, parse(params)?),
        "plan.add" => plans::add(&mut shared.lock(), parse(params)?),
        "plan.get" => plans::get(&shared.lock(), parse(params)?),
        "plan.list" => plans::list(&shared.lock(), parse(params)?),
        "plan.set" => plans::set(&mut shared.lock(), parse(params)?),
        "plan.reply" => plans::reply(&mut shared.lock(), parse(params)?),
        "plan.expand" => plans::expand(&mut shared.lock(), parse(params)?),
        "plan.start" => plans::start(&mut shared.lock(), parse(params)?),
        "plan.complete" => plans::complete(&mut shared.lock(), parse(params)?),
        "plan.archive" => plans::archive(&mut shared.lock(), parse(params)?),
        _ => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("no method {method}"),
        )),
    }
}

/// Replaces each repo in `params`, given by any of its names or as a checkout's path, with what it
/// goes by. A path fails when `repos.toml` could not be `read`.
fn name_repos(
    names: &Names,
    read: crate::repos::Result<()>,
    params: &mut Value,
) -> Result<(), RpcError> {
    let mut read = Some(read);
    for given in given_repos(params) {
        let Some(repo) = given.as_str() else {
            continue;
        };
        if repo::is_path(repo) {
            read.take().unwrap_or(Ok(()))?;
        }
        *given = json!(names.name(repo)?);
    }
    Ok(())
}

/// Every place a method takes a repo: `repo`, each of `repos`, and the `repo` of each of `steps` and
/// of each task stream in `tasks`.
fn given_repos(params: &mut Value) -> Vec<&mut Value> {
    let mut given = Vec::new();
    for (key, value) in params.as_object_mut().into_iter().flatten() {
        match key.as_str() {
            "repo" => given.push(value),
            "repos" => given.extend(value.as_array_mut().into_iter().flatten()),
            "steps" | "tasks" => given.extend(
                value
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                    .filter_map(|each| each.get_mut("repo")),
            ),
            _ => {}
        }
    }
    given
}

fn parse<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|e| RpcError::new(INVALID_PARAMS, e))
}

#[derive(Deserialize)]
struct AddParams {
    worktree: PathBuf,
    anchor: Value,
    body: String,
    #[serde(default = "review")]
    kind: String,
}

fn review() -> String {
    "review".to_owned()
}

fn add(state: &mut State, params: AddParams) -> Result<Value, RpcError> {
    let info = repo::info(&params.worktree)?;
    let mut anchor = params.anchor;
    let Some(fields) = anchor.as_object_mut() else {
        return Err(RpcError::new(INVALID_PARAMS, "anchor must be an object"));
    };
    fields.insert("state".into(), json!("ok"));
    let mut anchor: Anchor = parse(anchor)?;
    if let Anchor::Range {
        rev: Some(rev),
        subject: subject @ None,
        ..
    }
    | Anchor::File {
        rev,
        subject: subject @ None,
        ..
    }
    | Anchor::Message {
        rev,
        subject: subject @ None,
        ..
    } = &mut anchor
    {
        *subject = Some(repo::subject(&info.worktree, rev)?);
    }

    let note = Note {
        meta: Frontmatter {
            id: ulid::Ulid::generate().to_string(),
            kind: params.kind,
            created: now(),
            repo: Repo {
                remote: info.remote,
                worktree: info.worktree.to_string_lossy().into_owned(),
                branch: info.branch,
            },
            anchor,
            status: Status::Open,
            replies: Vec::new(),
        },
        body: params.body,
    };
    let dir = state.vault.join("notes").join(&info.slug);
    std::fs::create_dir_all(&dir).map_err(note::Error::from)?;
    let file = dir.join(format!("{}.md", note.meta.id));
    note::write(&file, &note)?;
    state.seen.insert(file.clone(), note.clone());
    state.index.upsert(&file)?;
    state.emit_added(&note, &file);
    Ok(note_json(&note, &file))
}

#[derive(Deserialize)]
struct ListParams {
    worktree: Option<PathBuf>,
    path: Option<String>,
    status: Option<Status>,
}

fn list(state: &State, params: ListParams) -> Result<Value, RpcError> {
    let filter = Filter {
        worktree: params
            .worktree
            .map(|w| canonical(&w).to_string_lossy().into_owned()),
        path: params.path,
        status: params.status,
    };
    Ok(json!(state.index.list(&filter)?))
}

#[derive(Deserialize)]
struct IdParams {
    id: String,
}

fn get(state: &State, params: IdParams) -> Result<Value, RpcError> {
    let entry = state.find(&params.id)?;
    Ok(note_json(&Note::read(&entry.file)?, &entry.file))
}

fn rm(state: &mut State, params: IdParams) -> Result<Value, RpcError> {
    let entry = state.find(&params.id)?;
    match std::fs::remove_file(&entry.file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(note::Error::from(e).into());
        }
        _ => {}
    }
    state.index.remove(&entry.file)?;
    state.seen.remove(&entry.file);
    state.emit_changed(&entry.id, &entry.file, &entry.worktree, true);
    Ok(Value::Null)
}

#[derive(Deserialize)]
struct ReplyParams {
    id: String,
    author: String,
    body: String,
}

fn reply(state: &mut State, params: ReplyParams) -> Result<Value, RpcError> {
    let entry = state.find(&params.id)?;
    let mut owned = Note::read(&entry.file)?.owned();
    owned.replies.push(Reply {
        author: params.author,
        at: now(),
        body: params.body,
    });
    let note = state.write_owned(&entry.file, &owned)?;
    Ok(note_json(&note, &entry.file))
}

#[derive(Deserialize)]
struct StatusParams {
    id: String,
    status: Status,
}

fn set_status(state: &mut State, params: StatusParams) -> Result<Value, RpcError> {
    let entry = state.find(&params.id)?;
    let mut owned = Note::read(&entry.file)?.owned();
    owned.status = params.status;
    let note = state.write_owned(&entry.file, &owned)?;
    Ok(note_json(&note, &entry.file))
}

#[derive(Deserialize)]
struct RefreshParams {
    worktree: PathBuf,
}

fn refresh(state: &mut State, params: RefreshParams) -> Result<Value, RpcError> {
    let filter = Filter {
        worktree: Some(canonical(&params.worktree).to_string_lossy().into_owned()),
        ..Filter::default()
    };
    let mut changed = Vec::new();
    let mut failed = Vec::new();
    for entry in state.index.list(&filter)? {
        match refresh_one(state, &entry) {
            Ok(Some(note)) => changed.push(note_json(&note, &entry.file)),
            Ok(None) => {}
            Err(e) => {
                failed.push(json!({"id": entry.id, "file": entry.file, "message": e.message}))
            }
        }
    }
    Ok(json!({"changed": changed, "failed": failed}))
}

/// Refreshes one note's anchor, writing it only when it moved. Returns the note if it did.
fn refresh_one(state: &mut State, entry: &Entry) -> Result<Option<Note>, RpcError> {
    let note = Note::read(&entry.file)?;
    let anchor = crate::anchor::refresh(&note.meta.anchor, Path::new(&entry.worktree))?;
    if anchor == note.meta.anchor {
        return Ok(None);
    }
    let mut owned = note.owned();
    owned.anchor = anchor;
    Ok(Some(state.write_owned(&entry.file, &owned)?))
}

#[derive(Deserialize)]
struct SubscribeParams {
    cwd: Option<PathBuf>,
}

fn subscribe(
    state: &mut State,
    conn: usize,
    tx: &Sender<String>,
    params: SubscribeParams,
) -> Result<Value, RpcError> {
    state.subscribers.retain(|s| s.conn != conn);
    state.subscribers.push(Subscriber {
        conn,
        cwd: params.cwd.as_deref().map(canonical),
        tx: tx.clone(),
    });
    let started = humantime::format_rfc3339_millis(state.started);
    Ok(json!({"started": started.to_string()}))
}

fn rebuild(state: &mut State) -> Result<Value, RpcError> {
    let report = state.index.rebuild()?;
    for skipped in &report.skipped {
        eprintln!("loomd: skipped {skipped}");
    }
    state.load_seen()?;
    Ok(json!({"indexed": report.indexed, "skipped": report.skipped.len()}))
}

/// A note as JSON: the shape `loom note inspect` prints, plus its `file`.
fn note_json(note: &Note, file: &Path) -> Value {
    let mut value = serde_json::to_value(note).expect("a note serializes to JSON");
    value["file"] = json!(file);
    value
}

/// Now, as UTC RFC 3339 to the second.
fn now() -> String {
    humantime::format_rfc3339_seconds(SystemTime::now()).to_string()
}

/// As [`now`], for a time that is compared with others.
fn now_to_the_millisecond() -> String {
    humantime::format_rfc3339_millis(SystemTime::now()).to_string()
}

/// `path` with symlinks resolved, so it compares equal to a worktree from git; as given if it
/// does not exist.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
pub(crate) const NOT_FOUND: i64 = -32001;
const DUPLICATE_ID: i64 = -32002;
pub(crate) const GIT_ERROR: i64 = -32003;
const NOTE_FILE_ERROR: i64 = -32004;
const CONTENDED: i64 = -32005;
const ALREADY_CLAIMED: i64 = -32006;
const PLAN_NOT_IN_PROGRESS: i64 = -32007;
const PLAN_NOT_COMPLETE: i64 = -32008;
const PLAN_UNFINISHED: i64 = -32009;
const ALREADY_EXISTS: i64 = -32010;
const PLAN_NOT_PROPOSED: i64 = -32011;
const TASK_CLOSED: i64 = -32012;
const ARCHIVED: i64 = -32013;
const BLOCKED: i64 = -32014;
const PLAN_REVISED: i64 = -32015;
pub(crate) const LABELS_HELD: i64 = -32016;
pub(crate) const NOT_A_RECEIVER: i64 = -32017;

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl ToString) -> RpcError {
        RpcError {
            code,
            message: message.to_string(),
            data: None,
        }
    }
}

impl From<note::Error> for RpcError {
    fn from(e: note::Error) -> RpcError {
        let code = match e {
            note::Error::Contended => CONTENDED,
            _ => NOTE_FILE_ERROR,
        };
        RpcError::new(code, e)
    }
}

impl From<index::Error> for RpcError {
    fn from(e: index::Error) -> RpcError {
        let code = match e {
            index::Error::File { .. } => NOTE_FILE_ERROR,
            _ => INTERNAL_ERROR,
        };
        RpcError::new(code, e)
    }
}

impl From<crate::categories::Error> for RpcError {
    fn from(e: crate::categories::Error) -> RpcError {
        RpcError::new(NOTE_FILE_ERROR, e)
    }
}

impl From<crate::repos::Error> for RpcError {
    fn from(e: crate::repos::Error) -> RpcError {
        RpcError::new(NOTE_FILE_ERROR, e)
    }
}

impl From<std::io::Error> for RpcError {
    fn from(e: std::io::Error) -> RpcError {
        RpcError::new(NOTE_FILE_ERROR, e)
    }
}

impl From<repo::Error> for RpcError {
    fn from(e: repo::Error) -> RpcError {
        let code = match e {
            repo::Error::Relative(_) => INVALID_PARAMS,
            _ => GIT_ERROR,
        };
        RpcError::new(code, e)
    }
}

impl From<crate::anchor::Error> for RpcError {
    fn from(e: crate::anchor::Error) -> RpcError {
        RpcError::new(GIT_ERROR, e)
    }
}
