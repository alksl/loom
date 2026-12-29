//! The page of review notes: what each one is on, its code, its text and its replies.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use askama::Template;
use serde::Deserialize;
use serde_json::json;
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::Failure;
use super::address::with_fields;
use super::board::{distinct_repos, is_same_repo};
use super::connection::{Connection, deadline};
use super::pages::{Reply, rendered, when};
use super::repos::listed_names;
use super::vault::last_part;
use crate::daemon::repo::owner_name;
use crate::note::{Anchor, AnchorState, Repo, Status};

const PATH: &str = "/notes";

/// How many notes are asked for at a time.
const AT_ONCE: usize = 8;

/// What the page's address asks for. A field left empty in the form is there but empty.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Filters {
    pub(super) repo: String,
    /// `open`, which is also what an empty one means, `addressed` or `all`.
    status: String,
}

impl Filters {
    fn is_repo(&self, repo: &str) -> bool {
        self.repo.is_empty() || is_same_repo(repo, &self.repo)
    }

    fn is_status(&self, status: Status) -> bool {
        self.status == "all" || self.status() == word(&status)
    }

    fn status(&self) -> &str {
        match self.status.as_str() {
            "" => "open",
            status => status,
        }
    }

    fn any(&self) -> bool {
        !self.repo.is_empty() || self.status() != "open"
    }
}

/// Every note in the vault, newest first.
pub(super) struct Notes {
    readable: Vec<Note>,
    unreadable: Vec<Unreadable>,
}

/// A note as `note.list` gives it, which leaves out most of what the page shows.
#[derive(Deserialize)]
struct Entry {
    id: String,
    file: PathBuf,
    status: Status,
}

#[derive(Deserialize)]
struct Note {
    /// What the repo goes by, as on the board, or the worktree when it has no name.
    #[serde(skip)]
    repo_name: String,
    id: String,
    kind: String,
    created: String,
    repo: Repo,
    anchor: Anchor,
    status: Status,
    body: String,
    replies: Vec<Reply>,
}

struct Unreadable {
    file: PathBuf,
    status: Status,
    reason: String,
}

enum Found {
    Note(Box<Note>),
    Unreadable(Unreadable),
    /// Removed since the notes were listed.
    Gone,
}

impl Notes {
    /// Lists the notes, reads each of them and then names their repos, all within the time one page has.
    pub(super) async fn load(loomd: &Arc<Connection>) -> Result<Notes, Failure> {
        let deadline = deadline();
        let entries: Vec<Entry> = loomd.call_by(deadline, "note.list", json!({})).await?;
        let mut entries = entries.into_iter();
        let mut notes = Notes {
            readable: Vec::new(),
            unreadable: Vec::new(),
        };
        let mut calls = JoinSet::new();
        loop {
            for entry in entries.by_ref().take(AT_ONCE - calls.len()) {
                calls.spawn(read(Arc::clone(loomd), entry, deadline));
            }
            let Some(found) = calls.join_next().await else {
                break;
            };
            match found.expect("reading a note does not panic")? {
                Found::Note(note) => notes.readable.push(*note),
                Found::Unreadable(note) => notes.unreadable.push(note),
                Found::Gone => {}
            }
        }
        name_repos(loomd, &mut notes.readable, deadline).await?;
        let newest = |a: &Note, b: &Note| (&b.created, &b.id).cmp(&(&a.created, &a.id));
        notes.readable.sort_by(newest);
        notes.unreadable.sort_by(|a, b| a.file.cmp(&b.file));
        Ok(notes)
    }
}

/// Reads one note. Only a loomd that cannot be reached is a failure of the page.
async fn read(loomd: Arc<Connection>, entry: Entry, deadline: Instant) -> Result<Found, Failure> {
    let note = loomd.call_by(deadline, "note.get", json!({"id": entry.id}));
    match note.await {
        Ok(note) => Ok(Found::Note(Box::new(note))),
        Err(Failure::Unreachable(message)) => Err(Failure::Unreachable(message)),
        Err(Failure::NotFound(_)) => Ok(Found::Gone),
        // loomd learns of a deleted file a moment after it is gone.
        Err(_) if is_deleted(&entry.file) => Ok(Found::Gone),
        Err(Failure::Loomd(reason)) => Ok(Found::Unreadable(Unreadable {
            file: entry.file,
            status: entry.status,
            reason,
        })),
    }
}

/// Gives each note the name of its repo: the listed one of its worktree, or of the name its remote
/// gave when the note was made, else that name itself.
async fn name_repos(
    loomd: &Arc<Connection>,
    notes: &mut [Note],
    deadline: Instant,
) -> Result<(), Failure> {
    let worktrees = notes.iter().map(|note| note.repo.worktree.clone());
    let by_worktree = listed_names(loomd, worktrees.collect(), deadline).await?;
    let unlisted = notes
        .iter()
        .filter(|note| !by_worktree.contains_key(&note.repo.worktree));
    let remotes = unlisted.filter_map(|note| owner_name(&note.repo.remote));
    let by_remote = listed_names(loomd, remotes.collect(), deadline).await?;
    for note in notes {
        let Repo {
            remote, worktree, ..
        } = &note.repo;
        note.repo_name = match (by_worktree.get(worktree), owner_name(remote)) {
            (Some(name), _) => name.clone(),
            (None, Some(name)) => by_remote.get(&name).cloned().unwrap_or(name),
            (None, None) => worktree.clone(),
        };
    }
    Ok(())
}

fn is_deleted(file: &Path) -> bool {
    matches!(file.try_exists(), Ok(false))
}

#[derive(Template)]
#[template(path = "notes.html")]
pub(super) struct NotesPage<'a> {
    filters: &'a Filters,
    repos: Vec<&'a str>,
    /// The values of the status filter, what each reads as, and how many notes it shows.
    statuses: Vec<(&'a str, &'a str, usize)>,
    /// How many addressed notes the chosen repo has that can be read.
    addressed: usize,
    notes: Vec<&'a Note>,
    /// Shown whatever repo is chosen, since theirs cannot be told.
    unreadable: Vec<&'a Unreadable>,
    /// Whether the vault has any note at all.
    any: bool,
}

impl<'a> NotesPage<'a> {
    pub(super) fn new(all: &'a Notes, filters: &'a Filters) -> NotesPage<'a> {
        let names = all.readable.iter().map(|note| note.repo_name.as_str());
        let in_repo: Vec<&Note> = all
            .readable
            .iter()
            .filter(|note| filters.is_repo(&note.repo_name))
            .collect();
        let readable = |status| in_repo.iter().filter(|n| n.status == status).count();
        let unreadable = |status| all.unreadable.iter().filter(|n| n.status == status).count();
        let count = |status| readable(status) + unreadable(status);
        NotesPage {
            filters,
            repos: distinct_repos(names, &filters.repo),
            statuses: status_choices(filters, count(Status::Open), count(Status::Addressed)),
            addressed: readable(Status::Addressed),
            unreadable: all
                .unreadable
                .iter()
                .filter(|n| filters.is_status(n.status))
                .collect(),
            any: !all.readable.is_empty() || !all.unreadable.is_empty(),
            notes: in_repo
                .into_iter()
                .filter(|n| filters.is_status(n.status))
                .collect(),
        }
    }
}

/// The choices of the status filter, and the one in the address even when it is none of them.
fn status_choices(filters: &Filters, open: usize, addressed: usize) -> Vec<(&str, &str, usize)> {
    let mut choices = vec![
        ("", "Open", open),
        ("addressed", "Addressed", addressed),
        ("all", "All", open + addressed),
    ];
    if !["open", "addressed", "all"].contains(&filters.status()) {
        choices.push((&filters.status, &filters.status, 0));
    }
    choices
}

impl Note {
    /// What the note is on.
    fn place(&self) -> String {
        match &self.anchor {
            Anchor::Range {
                path, start, end, ..
            } if start == end => format!("{path}:{start}"),
            Anchor::Range {
                path, start, end, ..
            } => format!("{path}:{start}-{end}"),
            Anchor::File { path, .. } => path.clone(),
            Anchor::Message { .. } => "Commit message".to_owned(),
        }
    }

    fn is_on_whole_file(&self) -> bool {
        matches!(self.anchor, Anchor::File { .. })
    }

    /// The commit the note is pinned to, with its subject when the note has that.
    fn commit(&self) -> Option<(&str, Option<&str>)> {
        match &self.anchor {
            Anchor::Range { rev, subject, .. } => Some((rev.as_deref()?, subject.as_deref())),
            Anchor::File { rev, subject, .. } | Anchor::Message { rev, subject, .. } => {
                Some((rev, subject.as_deref()))
            }
        }
    }

    fn snippet(&self) -> Option<&str> {
        match &self.anchor {
            Anchor::Range { snippet, .. } | Anchor::Message { snippet, .. } => Some(snippet),
            Anchor::File { .. } => None,
        }
    }

    /// What cannot be trusted once loomd has lost the note's place.
    fn doubt(&self) -> Option<String> {
        let (state, doubt) = match self.anchor {
            Anchor::Range { state, .. } => (state, "The lines may have moved"),
            Anchor::File { state, .. } => (state, "The file may have changed"),
            Anchor::Message { state, .. } => (state, "The message may have changed"),
        };
        let reason = match state {
            AnchorState::Ok => return None,
            AnchorState::Drifted => "loom did not find this text there, or found it more than once",
            AnchorState::Orphaned => "the commit is no longer on the branch",
        };
        Some(format!("{doubt}: {reason}."))
    }
}

fn word(status: &Status) -> &'static str {
    match status {
        Status::Open => "open",
        Status::Addressed => "addressed",
    }
}

/// The start of a commit's hash, enough to know it by.
fn short(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}
