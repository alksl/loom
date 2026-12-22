//! The SQLite index over the vault's note, task, plan and message files.
//!
//! The files under `<vault>/notes/<repo-slug>/`, `tasks/`, `plans/`, `messages/` and `archive/` are
//! the truth. The index holds one row per file that parses, keyed by the file's path, and can be
//! deleted and rebuilt at any time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::note::{Anchor, AnchorState, Note, Status};
use crate::{message, plan, task};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{}: {source}", file.display())]
    File {
        file: PathBuf,
        source: crate::note::Error,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Index {
    vault: PathBuf,
    db: rusqlite::Connection,
}

/// What a rebuild or sync did.
#[derive(Debug, Default)]
pub struct Report {
    pub indexed: usize,
    pub removed: usize,
    /// Files that failed to parse. They have no row until they parse again.
    pub skipped: Vec<Error>,
}

/// Narrows [`Index::list`]; `None` matches anything.
#[derive(Debug, Default, Clone)]
pub struct Filter {
    pub worktree: Option<String>,
    pub path: Option<String>,
    pub status: Option<Status>,
}

/// One note as the index knows it: enough to open its file and jump to its anchor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub id: String,
    pub file: PathBuf,
    pub worktree: String,
    pub path: Option<String>,
    pub start: Option<u32>,
    pub end: Option<u32>,
    pub state: AnchorState,
    pub status: Status,
}

/// What a vault file holds, by where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Note,
    Task { archived: bool },
    Plan { archived: bool },
    Message { archived: bool },
}

/// A task as the index knows it: its frontmatter without `replies`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub file: PathBuf,
    pub archived: bool,
    pub meta: task::Frontmatter,
}

/// A plan as the index knows it: its frontmatter without `replies`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanRow {
    pub file: PathBuf,
    pub archived: bool,
    pub meta: plan::Frontmatter,
}

/// A message as the index knows it: all of it but the body.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageRow {
    pub file: PathBuf,
    pub archived: bool,
    pub meta: message::Frontmatter,
}

impl Index {
    /// Opens the index at `db` for the vault rooted at `vault`, creating the database if needed.
    /// A database written by another schema version is emptied, to be refilled by a sync.
    pub fn open(vault: &Path, db: &Path) -> Result<Index> {
        if let Some(dir) = db.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let db = rusqlite::Connection::open(db)?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            db.execute_batch(&format!(
                "DROP TABLE IF EXISTS notes;
                 DROP TABLE IF EXISTS tasks;
                 DROP TABLE IF EXISTS task_pairs;
                 DROP TABLE IF EXISTS plans;
                 DROP TABLE IF EXISTS messages;
                 {SCHEMA}
                 PRAGMA user_version = {SCHEMA_VERSION};"
            ))?;
        }
        Ok(Index {
            vault: vault.to_owned(),
            db,
        })
    }

    /// Replaces every row with what the files say now.
    pub fn rebuild(&mut self) -> Result<Report> {
        let files = self.scan()?;
        let tx = self.db.transaction()?;
        tx.execute_batch(
            "DELETE FROM notes; DELETE FROM tasks; DELETE FROM task_pairs; DELETE FROM plans;
             DELETE FROM messages;",
        )?;
        let mut report = Report::default();
        for (kind, file) in files {
            report.record(index_file(&tx, kind, &file))?;
        }
        tx.commit()?;
        Ok(report)
    }

    /// Reindexes the files that are new, or whose mtime differs from the stored one, and drops
    /// the rows of files that are gone.
    pub fn sync(&mut self) -> Result<Report> {
        let files = self.scan()?;
        let tx = self.db.transaction()?;
        let mut stored: HashMap<String, i64> = tx
            .prepare(
                "SELECT note_file, mtime FROM notes
                 UNION ALL SELECT file, mtime FROM tasks
                 UNION ALL SELECT file, mtime FROM plans
                 UNION ALL SELECT file, mtime FROM messages",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut report = Report::default();
        for (kind, file) in files {
            let known = stored.remove(&key(&file));
            if known != Some(mtime(&file)?) {
                report.record(index_file(&tx, kind, &file))?;
            }
        }
        for file in stored.keys() {
            remove_rows(&tx, file)?;
            report.removed += 1;
        }
        tx.commit()?;
        Ok(report)
    }

    /// Reindexes one vault file. If it no longer parses, its row is dropped and the parse error
    /// returned as [`Error::File`]. A path the vault does not index is ignored.
    pub fn upsert(&mut self, file: &Path) -> Result<()> {
        match self.kind(file) {
            Some(kind) => index_file(&self.db, kind, file),
            None => Ok(()),
        }
    }

    pub fn remove(&mut self, file: &Path) -> Result<()> {
        remove_rows(&self.db, &key(file))
    }

    /// What `file` holds, or `None` for a path outside the indexed parts of the vault.
    pub fn kind(&self, file: &Path) -> Option<Kind> {
        kind(&self.vault, file)
    }

    /// Every task, archived or not, oldest first.
    pub fn tasks(&self) -> Result<Vec<TaskRow>> {
        self.select_tasks("ORDER BY created, id", [])
    }

    /// Every row whose task has `id`, sorted by file. More than one means copies of a task.
    pub fn tasks_by_id(&self, id: &str) -> Result<Vec<TaskRow>> {
        self.select_tasks("WHERE id = ?1 ORDER BY file", [id])
    }

    /// Every task that `(source, external_id)` points at, as its creator or as a link.
    pub fn tasks_by_pair(&self, source: &str, external_id: &str) -> Result<Vec<TaskRow>> {
        self.select_tasks(
            "WHERE file IN (SELECT file FROM task_pairs WHERE source = ?1 AND external_id = ?2)
             ORDER BY file",
            [source, external_id],
        )
    }

    /// Every task in `tasks/` whose `key` is `key`.
    pub fn live_tasks_by_key(&self, key: &str) -> Result<Vec<TaskRow>> {
        self.select_tasks("WHERE key = ?1 AND archived = 0 ORDER BY file", [key])
    }

    /// The tasks of the plan `slug`, archived or not, in id order.
    pub fn tasks_in_plan(&self, slug: &str) -> Result<Vec<TaskRow>> {
        self.select_tasks("WHERE plan = ?1 ORDER BY id", [slug])
    }

    pub fn task_by_file(&self, file: &Path) -> Result<Option<TaskRow>> {
        Ok(self.select_tasks("WHERE file = ?1", [key(file)])?.pop())
    }

    fn select_tasks(&self, clauses: &str, params: impl rusqlite::Params) -> Result<Vec<TaskRow>> {
        let rows = self.select_meta("tasks", clauses, params)?;
        Ok(rows
            .into_iter()
            .map(|(file, archived, meta)| TaskRow {
                file,
                archived,
                meta,
            })
            .collect())
    }

    /// Every plan, archived or not, oldest first.
    pub fn plans(&self) -> Result<Vec<PlanRow>> {
        self.select_plans("ORDER BY created, slug", [])
    }

    /// Every row whose plan has `slug`, sorted by file. More than one means copies of a plan.
    pub fn plans_by_slug(&self, slug: &str) -> Result<Vec<PlanRow>> {
        self.select_plans("WHERE slug = ?1 ORDER BY file", [slug])
    }

    pub fn plan_by_file(&self, file: &Path) -> Result<Option<PlanRow>> {
        Ok(self.select_plans("WHERE file = ?1", [key(file)])?.pop())
    }

    fn select_plans(&self, clauses: &str, params: impl rusqlite::Params) -> Result<Vec<PlanRow>> {
        let rows = self.select_meta("plans", clauses, params)?;
        Ok(rows
            .into_iter()
            .map(|(file, archived, meta)| PlanRow {
                file,
                archived,
                meta,
            })
            .collect())
    }

    /// Every message, archived or not, oldest first.
    pub fn messages(&self) -> Result<Vec<MessageRow>> {
        self.select_messages("ORDER BY created, id", [])
    }

    /// Every row whose message has `id`, sorted by file. More than one means copies of a message.
    pub fn messages_by_id(&self, id: &str) -> Result<Vec<MessageRow>> {
        self.select_messages("WHERE id = ?1 ORDER BY file", [id])
    }

    fn select_messages(
        &self,
        clauses: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<MessageRow>> {
        let rows = self.select_meta("messages", clauses, params)?;
        Ok(rows
            .into_iter()
            .map(|(file, archived, meta)| MessageRow {
                file,
                archived,
                meta,
            })
            .collect())
    }

    /// The `file`, `archived` and parsed `meta` of the rows of `table` that `clauses` picks.
    fn select_meta<M: DeserializeOwned>(
        &self,
        table: &str,
        clauses: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<(PathBuf, bool, M)>> {
        let sql = format!("SELECT file, archived, meta FROM {table} {clauses}");
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map(params, |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (file, archived, meta) = row?;
            let meta = serde_json::from_str(&meta).expect("the index stores what it serialized");
            Ok((PathBuf::from(file), archived, meta))
        })
        .collect()
    }

    /// The notes matching `filter`, oldest first.
    pub fn list(&self, filter: &Filter) -> Result<Vec<Entry>> {
        let status = filter.status.map(status_str);
        self.select(
            "WHERE (?1 IS NULL OR worktree = ?1)
               AND (?2 IS NULL OR path = ?2)
               AND (?3 IS NULL OR status = ?3)
             ORDER BY created, id",
            rusqlite::params![filter.worktree, filter.path, status],
        )
    }

    /// Every row whose note has `id`, sorted by file. More than one means copies of a note.
    pub fn by_id(&self, id: &str) -> Result<Vec<Entry>> {
        self.select("WHERE id = ?1 ORDER BY note_file", [id])
    }

    pub fn by_file(&self, file: &Path) -> Result<Option<Entry>> {
        Ok(self.select("WHERE note_file = ?1", [key(file)])?.pop())
    }

    fn select(&self, clauses: &str, params: impl rusqlite::Params) -> Result<Vec<Entry>> {
        let sql = format!(
            r#"SELECT id, note_file, worktree, path, start, "end", state, status
               FROM notes {clauses}"#
        );
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map(params, |row| {
            Ok(Entry {
                id: row.get(0)?,
                file: PathBuf::from(row.get::<_, String>(1)?),
                worktree: row.get(2)?,
                path: row.get(3)?,
                start: row.get(4)?,
                end: row.get(5)?,
                state: parse_state(&row.get::<_, String>(6)?),
                status: parse_status(&row.get::<_, String>(7)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every file the vault indexes, with what it holds, sorted.
    fn scan(&self) -> Result<Vec<(Kind, PathBuf)>> {
        let mut dirs = Vec::new();
        for slug in read_dir_if_exists(&self.vault.join("notes"))? {
            if slug.is_dir() {
                dirs.push(slug);
            }
        }
        for dir in [
            "tasks",
            "plans",
            "messages",
            "archive/tasks",
            "archive/plans",
            "archive/messages",
        ] {
            dirs.push(self.vault.join(dir));
        }
        let mut files = Vec::new();
        for dir in dirs {
            for file in read_dir_if_exists(&dir)? {
                if let Some(kind) = self.kind(&file)
                    && file.is_file()
                {
                    files.push((kind, file));
                }
            }
        }
        files.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(files)
    }
}

/// What `file` holds, by where it sits in `vault`, or `None` for a path the vault doesn't index.
pub fn kind(vault: &Path, file: &Path) -> Option<Kind> {
    if file.extension().is_none_or(|ext| ext != "md") {
        return None;
    }
    let relative = file.strip_prefix(vault).ok()?;
    let dirs: Vec<_> = relative
        .parent()?
        .iter()
        .filter_map(|d| d.to_str())
        .collect();
    match dirs[..] {
        ["notes", _] => Some(Kind::Note),
        ["tasks"] => Some(Kind::Task { archived: false }),
        ["archive", "tasks"] => Some(Kind::Task { archived: true }),
        ["plans"] => Some(Kind::Plan { archived: false }),
        ["archive", "plans"] => Some(Kind::Plan { archived: true }),
        ["messages"] => Some(Kind::Message { archived: false }),
        ["archive", "messages"] => Some(Kind::Message { archived: true }),
        _ => None,
    }
}

const SCHEMA_VERSION: i64 = 3;

const SCHEMA: &str = r#"
CREATE TABLE notes (
    note_file TEXT PRIMARY KEY,
    id        TEXT NOT NULL,
    kind      TEXT NOT NULL,
    remote    TEXT NOT NULL,
    worktree  TEXT NOT NULL,
    branch    TEXT NOT NULL,
    path      TEXT,
    start     INTEGER,
    "end"     INTEGER,
    rev       TEXT,
    state     TEXT NOT NULL,
    status    TEXT NOT NULL,
    created   TEXT NOT NULL,
    mtime     INTEGER NOT NULL
);
CREATE INDEX notes_id ON notes (id);
CREATE INDEX notes_worktree ON notes (worktree, path);
CREATE TABLE tasks (
    file      TEXT PRIMARY KEY,
    id        TEXT NOT NULL,
    created   TEXT NOT NULL,
    key       TEXT,
    plan      TEXT,
    archived  INTEGER NOT NULL,
    meta      TEXT NOT NULL,
    mtime     INTEGER NOT NULL
);
CREATE INDEX tasks_id ON tasks (id);
CREATE INDEX tasks_key ON tasks (key);
CREATE INDEX tasks_plan ON tasks (plan);
CREATE TABLE task_pairs (
    file        TEXT NOT NULL,
    source      TEXT NOT NULL,
    external_id TEXT NOT NULL
);
CREATE INDEX task_pairs_pair ON task_pairs (source, external_id);
CREATE INDEX task_pairs_file ON task_pairs (file);
CREATE TABLE plans (
    file      TEXT PRIMARY KEY,
    slug      TEXT NOT NULL,
    created   TEXT NOT NULL,
    archived  INTEGER NOT NULL,
    meta      TEXT NOT NULL,
    mtime     INTEGER NOT NULL
);
CREATE INDEX plans_slug ON plans (slug);
CREATE TABLE messages (
    file      TEXT PRIMARY KEY,
    id        TEXT NOT NULL,
    created   TEXT NOT NULL,
    archived  INTEGER NOT NULL,
    meta      TEXT NOT NULL,
    mtime     INTEGER NOT NULL
);
CREATE INDEX messages_id ON messages (id);
"#;

impl Report {
    /// Counts the outcome of indexing one file, keeping parse errors and passing others up.
    fn record(&mut self, outcome: Result<()>) -> Result<()> {
        match outcome {
            Ok(()) => self.indexed += 1,
            Err(e @ Error::File { .. }) => self.skipped.push(e),
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

fn remove_rows(db: &rusqlite::Connection, file: &str) -> Result<()> {
    db.execute("DELETE FROM notes WHERE note_file = ?1", [file])?;
    db.execute("DELETE FROM tasks WHERE file = ?1", [file])?;
    db.execute("DELETE FROM task_pairs WHERE file = ?1", [file])?;
    db.execute("DELETE FROM plans WHERE file = ?1", [file])?;
    db.execute("DELETE FROM messages WHERE file = ?1", [file])?;
    Ok(())
}

/// Replaces the row for `file` with what it says now, or drops the row if it does not parse.
fn index_file(db: &rusqlite::Connection, kind: Kind, file: &Path) -> Result<()> {
    remove_rows(db, &key(file))?;
    // Stat before reading, so a write that lands in between leaves a newer mtime for sync.
    let mtime = mtime(file)?;
    let parse_error = |source| Error::File {
        file: file.to_owned(),
        source,
    };
    match kind {
        Kind::Note => {}
        Kind::Task { archived } => {
            let mut task = task::Task::read(file).map_err(parse_error)?;
            for (source, external_id) in task.pairs() {
                db.execute(
                    "INSERT INTO task_pairs (file, source, external_id) VALUES (?1, ?2, ?3)",
                    [key(file).as_str(), source, external_id],
                )?;
            }
            task.meta.replies.clear();
            let meta = &task.meta;
            db.execute(
                "INSERT INTO tasks (file, id, created, key, plan, archived, meta, mtime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    key(file),
                    meta.id,
                    meta.created,
                    meta.key,
                    meta.plan,
                    archived,
                    serde_json::to_string(meta).expect("frontmatter serializes to JSON"),
                    mtime,
                ],
            )?;
            return Ok(());
        }
        Kind::Plan { archived } => {
            let mut plan = plan::Plan::read(file).map_err(parse_error)?;
            plan.meta.replies.clear();
            let meta = &plan.meta;
            db.execute(
                "INSERT INTO plans (file, slug, created, archived, meta, mtime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    key(file),
                    meta.slug,
                    meta.created,
                    archived,
                    serde_json::to_string(meta).expect("frontmatter serializes to JSON"),
                    mtime,
                ],
            )?;
            return Ok(());
        }
        Kind::Message { archived } => {
            let meta = message::Message::read(file).map_err(parse_error)?.meta;
            db.execute(
                "INSERT INTO messages (file, id, created, archived, meta, mtime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    key(file),
                    meta.id,
                    meta.created,
                    archived,
                    serde_json::to_string(&meta).expect("frontmatter serializes to JSON"),
                    mtime,
                ],
            )?;
            return Ok(());
        }
    }
    let note = Note::read(file).map_err(parse_error)?;
    let meta = &note.meta;
    let (path, start, end, rev, state) = match &meta.anchor {
        Anchor::Range {
            path,
            start,
            end,
            rev,
            state,
            ..
        } => (Some(path), Some(start), Some(end), rev.as_ref(), state),
        Anchor::File {
            path, rev, state, ..
        } => (Some(path), None, None, Some(rev), state),
        Anchor::Message { rev, state, .. } => (None, None, None, Some(rev), state),
    };
    db.execute(
        r#"INSERT INTO notes (note_file, id, kind, remote, worktree, branch, path, start, "end",
                              rev, state, status, created, mtime)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"#,
        rusqlite::params![
            key(file),
            meta.id,
            meta.kind,
            meta.repo.remote,
            meta.repo.worktree,
            meta.repo.branch,
            path,
            start,
            end,
            rev,
            state_str(*state),
            status_str(meta.status),
            meta.created,
            mtime,
        ],
    )?;
    Ok(())
}

fn key(file: &Path) -> String {
    file.to_string_lossy().into_owned()
}

/// Nanoseconds since the epoch.
fn mtime(file: &Path) -> Result<i64> {
    let modified = std::fs::metadata(file)?.modified()?;
    let since_epoch = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    Ok(i64::try_from(since_epoch.as_nanos()).unwrap_or(i64::MAX))
}

fn read_dir_if_exists(dir: &Path) -> Result<Vec<PathBuf>> {
    match std::fs::read_dir(dir) {
        Ok(entries) => Ok(entries
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn state_str(state: AnchorState) -> &'static str {
    match state {
        AnchorState::Ok => "ok",
        AnchorState::Drifted => "drifted",
        AnchorState::Orphaned => "orphaned",
    }
}

fn parse_state(s: &str) -> AnchorState {
    match s {
        "drifted" => AnchorState::Drifted,
        "orphaned" => AnchorState::Orphaned,
        _ => AnchorState::Ok,
    }
}

fn status_str(status: Status) -> &'static str {
    match status {
        Status::Open => "open",
        Status::Addressed => "addressed",
    }
}

fn parse_status(s: &str) -> Status {
    match s {
        "addressed" => Status::Addressed,
        _ => Status::Open,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::time::Duration;

    use super::*;

    struct Vault {
        dir: tempfile::TempDir,
    }

    impl Vault {
        fn new() -> Vault {
            Vault {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().join("vault")
        }

        fn db(&self) -> PathBuf {
            self.dir.path().join("index.db")
        }

        fn open(&self) -> Index {
            Index::open(&self.root(), &self.db()).unwrap()
        }

        fn file(&self, slug: &str, id: &str) -> PathBuf {
            self.root()
                .join("notes")
                .join(slug)
                .join(format!("{id}.md"))
        }

        fn write(&self, slug: &str, id: &str, text: &str) -> PathBuf {
            let file = self.file(slug, id);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            file
        }

        /// Rewrites a note with a later mtime, so the change shows even on a coarse clock.
        fn rewrite(&self, file: &Path, text: &str) {
            std::fs::write(file, text).unwrap();
            let later = SystemTime::now() + Duration::from_secs(5);
            File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
    }

    fn note(id: &str, worktree: &str, anchor: &str, status: &str) -> String {
        format!(
            "---\nid: {id}\nkind: review\ncreated: 2026-11-14T10:02:00Z\n\
             repo: {{ remote: git@example.com:acme/shop.git, \
             worktree: {worktree}, branch: feat }}\n\
             anchor: {anchor}\nstatus: {status}\n---\nbody of {id}\n"
        )
    }

    fn range(path: &str, start: u32, end: u32) -> String {
        format!(
            "{{ type: range, path: {path}, start: {start}, end: {end}, state: ok, snippet: x }}"
        )
    }

    const MESSAGE: &str = "{ type: message, rev: 4f2a9c1, state: orphaned, snippet: before tax }";

    fn ids(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.id.as_str()).collect()
    }

    fn all(index: &Index) -> Vec<Entry> {
        index.list(&Filter::default()).unwrap()
    }

    #[test]
    fn index_rebuild_lists_every_note_with_its_anchor() {
        let vault = Vault::new();
        let a = vault.write(
            "shop",
            "a",
            &note("a", "/src/shop", &range("lib/cart.rb", 39, 40), "open"),
        );
        let b = vault.write("blog", "b", &note("b", "/src/blog", MESSAGE, "addressed"));
        let mut index = vault.open();

        let report = index.rebuild().unwrap();

        assert_eq!(report.indexed, 2);
        assert_eq!(
            all(&index),
            [
                Entry {
                    id: "a".into(),
                    file: a,
                    worktree: "/src/shop".into(),
                    path: Some("lib/cart.rb".into()),
                    start: Some(39),
                    end: Some(40),
                    state: AnchorState::Ok,
                    status: Status::Open,
                },
                Entry {
                    id: "b".into(),
                    file: b,
                    worktree: "/src/blog".into(),
                    path: None,
                    start: None,
                    end: None,
                    state: AnchorState::Orphaned,
                    status: Status::Addressed,
                },
            ]
        );
    }

    #[test]
    fn index_rebuild_skips_and_reports_a_file_that_does_not_parse() {
        let vault = Vault::new();
        vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));
        let broken = vault.write("shop", "broken", "no frontmatter here\n");
        let mut index = vault.open();

        let report = index.rebuild().unwrap();

        assert_eq!(report.indexed, 1);
        assert!(
            matches!(&report.skipped[..], [Error::File { file, .. }] if *file == broken),
            "{report:?}"
        );
        assert_eq!(ids(&all(&index)), ["a"]);
    }

    #[test]
    fn index_rebuild_ignores_files_outside_notes_slug_md() {
        let vault = Vault::new();
        vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));
        std::fs::write(vault.file("shop", "a").with_extension("md~"), "backup").unwrap();
        std::fs::write(vault.root().join("notes").join("stray.md"), "stray").unwrap();
        let mut index = vault.open();

        let report = index.rebuild().unwrap();

        assert!(report.skipped.is_empty(), "{report:?}");
        assert_eq!(ids(&all(&index)), ["a"]);
    }

    #[test]
    fn index_rebuild_of_a_missing_vault_is_empty() {
        let vault = Vault::new();
        let mut index = vault.open();

        assert_eq!(index.rebuild().unwrap().indexed, 0);
        assert!(all(&index).is_empty());
    }

    #[test]
    fn index_rebuild_drops_rows_whose_files_are_gone() {
        let vault = Vault::new();
        let a = vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));
        vault.write("shop", "b", &note("b", "/src/shop", MESSAGE, "open"));
        let mut index = vault.open();
        index.rebuild().unwrap();

        std::fs::remove_file(a).unwrap();
        index.rebuild().unwrap();

        assert_eq!(ids(&all(&index)), ["b"]);
    }

    #[test]
    fn index_list_filters_by_worktree_path_and_status() {
        let vault = Vault::new();
        let notes = [
            ("a", "/src/shop", range("lib/cart.rb", 1, 2), "open"),
            ("b", "/src/shop", range("lib/tax.rb", 3, 3), "open"),
            ("c", "/src/shop", range("lib/cart.rb", 5, 6), "addressed"),
            ("d", "/src/shop-feat", range("lib/cart.rb", 1, 2), "open"),
        ];
        for (id, worktree, anchor, status) in &notes {
            vault.write("shop", id, &note(id, worktree, anchor, status));
        }
        let mut index = vault.open();
        index.rebuild().unwrap();
        let list = |worktree: Option<&str>, path: Option<&str>, status: Option<Status>| {
            let filter = Filter {
                worktree: worktree.map(Into::into),
                path: path.map(Into::into),
                status,
            };
            ids(&index.list(&filter).unwrap())
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        };

        assert_eq!(list(None, None, None), ["a", "b", "c", "d"]);
        assert_eq!(list(Some("/src/shop"), None, None), ["a", "b", "c"]);
        assert_eq!(list(None, Some("lib/cart.rb"), None), ["a", "c", "d"]);
        assert_eq!(list(None, None, Some(Status::Addressed)), ["c"]);
        assert_eq!(
            list(Some("/src/shop"), Some("lib/cart.rb"), Some(Status::Open)),
            ["a"]
        );
    }

    #[test]
    fn index_by_id_finds_every_file_that_claims_the_id() {
        let vault = Vault::new();
        let a = vault.write("shop", "a", &note("dup", "/src/shop", MESSAGE, "open"));
        let b = vault.write("blog", "b", &note("dup", "/src/blog", MESSAGE, "open"));
        vault.write("shop", "c", &note("c", "/src/shop", MESSAGE, "open"));
        let mut index = vault.open();
        index.rebuild().unwrap();

        let files: Vec<_> = index
            .by_id("dup")
            .unwrap()
            .into_iter()
            .map(|e| e.file)
            .collect();

        assert_eq!(files, [b, a]);
        assert!(index.by_id("missing").unwrap().is_empty());
    }

    #[test]
    fn index_by_file_finds_the_row_of_one_file() {
        let vault = Vault::new();
        let a = vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));
        let mut index = vault.open();
        index.rebuild().unwrap();

        assert_eq!(index.by_file(&a).unwrap().map(|e| e.id), Some("a".into()));
        assert_eq!(index.by_file(&vault.file("shop", "b")).unwrap(), None);
    }

    #[test]
    fn index_upsert_and_remove_track_one_file() {
        let vault = Vault::new();
        let mut index = vault.open();
        let a = vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));

        index.upsert(&a).unwrap();
        assert_eq!(all(&index)[0].status, Status::Open);

        vault.rewrite(&a, &note("a", "/src/shop", MESSAGE, "addressed"));
        index.upsert(&a).unwrap();
        assert_eq!(all(&index).len(), 1);
        assert_eq!(all(&index)[0].status, Status::Addressed);

        index.remove(&a).unwrap();
        assert!(all(&index).is_empty());
    }

    #[test]
    fn index_upsert_of_a_file_that_stops_parsing_drops_its_row() {
        let vault = Vault::new();
        let mut index = vault.open();
        let a = vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));
        index.upsert(&a).unwrap();

        vault.rewrite(&a, "---\nid: [unclosed\n---\n");

        assert!(matches!(index.upsert(&a), Err(Error::File { file, .. }) if file == a));
        assert!(all(&index).is_empty());
    }

    #[test]
    fn index_sync_reindexes_only_new_changed_and_deleted_files() {
        let vault = Vault::new();
        let kept = vault.write("shop", "kept", &note("kept", "/src/shop", MESSAGE, "open"));
        let changed = vault.write(
            "shop",
            "changed",
            &note("changed", "/src/shop", MESSAGE, "open"),
        );
        let gone = vault.write("shop", "gone", &note("gone", "/src/shop", MESSAGE, "open"));
        vault.open().rebuild().unwrap();

        vault.rewrite(
            &changed,
            &note("changed", "/src/shop", MESSAGE, "addressed"),
        );
        std::fs::remove_file(gone).unwrap();
        vault.write("shop", "new", &note("new", "/src/shop", MESSAGE, "open"));
        // Same mtime, different content: sync must trust the mtime and leave it alone.
        let mtime = std::fs::metadata(&kept).unwrap().modified().unwrap();
        std::fs::write(&kept, note("kept", "/src/shop", MESSAGE, "addressed")).unwrap();
        File::options()
            .write(true)
            .open(&kept)
            .unwrap()
            .set_modified(mtime)
            .unwrap();

        let mut index = vault.open();
        let report = index.sync().unwrap();

        assert_eq!((report.indexed, report.removed), (2, 1), "{report:?}");
        let statuses: Vec<_> = all(&index).into_iter().map(|e| (e.id, e.status)).collect();
        assert_eq!(
            statuses,
            [
                ("changed".to_string(), Status::Addressed),
                ("kept".to_string(), Status::Open),
                ("new".to_string(), Status::Open),
            ]
        );
        assert_eq!(index.sync().unwrap().indexed, 0);
    }

    #[test]
    fn index_sync_reports_a_broken_file_on_every_start() {
        let vault = Vault::new();
        let broken = vault.write("shop", "broken", "no frontmatter\n");
        vault.open().sync().unwrap();

        let report = vault.open().sync().unwrap();

        assert!(
            matches!(&report.skipped[..], [Error::File { file, .. }] if *file == broken),
            "{report:?}"
        );
    }

    #[test]
    fn index_is_rebuilt_from_files_after_the_database_is_deleted() {
        let vault = Vault::new();
        vault.write("shop", "a", &note("a", "/src/shop", MESSAGE, "open"));
        let mut index = vault.open();
        index.rebuild().unwrap();
        let before = all(&index);
        drop(index);

        std::fs::remove_file(vault.db()).unwrap();
        let mut index = vault.open();
        index.sync().unwrap();

        assert_eq!(all(&index), before);
    }
}
