//! The named documents of a task or plan: where each is, the `document.*` methods, and what the
//! task and plan methods and the watcher share with them. A task's research is its document named
//! `research`, which `task.research` and `task.research_edit` write as well.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::plans::Batch;
use super::tasks::invalid;
use super::{ALREADY_EXISTS, ARCHIVED, DUPLICATE_ID, NOT_FOUND, RpcError, State, now};
use crate::anchor;
use crate::index::{PlanRow, TaskRow};
use crate::plan::{Plan, valid_slug};
use crate::task::{Comment, Task};

/// The document `task.get` and `plan.get` return in full.
pub(super) const RESEARCH: &str = "research";

/// The task or plan a document belongs to, as the index knows it. Its key is a plain file name, so
/// no path made from it leaves the vault.
pub(super) enum Owner {
    Task(Box<TaskRow>),
    Plan(Box<PlanRow>),
}

impl TryFrom<TaskRow> for Owner {
    type Error = RpcError;

    fn try_from(row: TaskRow) -> Result<Owner, RpcError> {
        check_key(&row.meta.id, &row.file)?;
        Ok(Owner::Task(Box::new(row)))
    }
}

impl TryFrom<PlanRow> for Owner {
    type Error = RpcError;

    fn try_from(row: PlanRow) -> Result<Owner, RpcError> {
        check_key(&row.meta.slug, &row.file)?;
        Ok(Owner::Plan(Box::new(row)))
    }
}

/// Fails unless `key`, the id or slug in `file`, is a plain file name. A person can write any.
fn check_key(key: &str, file: &Path) -> Result<(), RpcError> {
    if is_plain_name(key) {
        Ok(())
    } else {
        Err(invalid(format!(
            "{key:?} in {} is not a plain file name, so it can have no documents",
            file.display()
        )))
    }
}

/// Whether `key` is one path component that names something in the directory it is joined to.
fn is_plain_name(key: &str) -> bool {
    let mut components = Path::new(key).components();
    matches!(components.next(), Some(Component::Normal(name)) if name == key)
}

impl Owner {
    /// The task's id or the plan's slug.
    fn key(&self) -> &str {
        match self {
            Owner::Task(row) => &row.meta.id,
            Owner::Plan(row) => &row.meta.slug,
        }
    }

    fn archived(&self) -> bool {
        match self {
            Owner::Task(row) => row.archived,
            Owner::Plan(row) => row.archived,
        }
    }

    /// The owner as an error names it.
    fn label(&self) -> String {
        match self {
            Owner::Task(row) => format!("task {}", row.meta.id),
            Owner::Plan(row) => format!("plan {}", row.meta.slug),
        }
    }

    /// The directory of the owner's documents, which holds all of them but a task's research.
    fn dir(&self, vault: &Path, archived: bool) -> PathBuf {
        let kind = match self {
            Owner::Task(_) => "tasks",
            Owner::Plan(_) => "plans",
        };
        documents_dir(vault, archived).join(kind).join(self.key())
    }

    /// The file of the owner's document `name`, whether or not there is one.
    fn file(&self, vault: &Path, name: &str) -> PathBuf {
        match self {
            Owner::Task(row) if name == RESEARCH => {
                research_file(vault, &row.meta.id, row.archived)
            }
            _ => self.dir(vault, self.archived()).join(format!("{name}.md")),
        }
    }

    /// The comments on all of the owner's documents, as its file has them now.
    fn comments(&self) -> Result<Vec<Comment>, RpcError> {
        Ok(match self {
            Owner::Task(row) => Task::read(&row.file)?.meta.comments,
            Owner::Plan(row) => Plan::read(&row.file)?.meta.comments,
        })
    }

    /// The names of the documents the owner has a file for.
    fn names(&self, vault: &Path) -> Vec<String> {
        let mut names: Vec<String> = files_in(&self.dir(vault, self.archived()))
            .iter()
            .filter_map(|file| document_name(file))
            .filter(|name| matches!(self, Owner::Plan(_)) || *name != RESEARCH)
            .map(str::to_owned)
            .collect();
        if matches!(self, Owner::Task(_)) && self.file(vault, RESEARCH).is_file() {
            names.push(RESEARCH.to_owned());
        }
        names
    }
}

fn documents_dir(vault: &Path, archived: bool) -> PathBuf {
    vault.join(if archived {
        "archive/documents"
    } else {
        "documents"
    })
}

/// A task's research file: `research/<id>.md`, or under `archive/` once the task is archived.
fn research_file(vault: &Path, id: &str, archived: bool) -> PathBuf {
    let dir = if archived {
        "archive/research"
    } else {
        "research"
    };
    vault.join(dir).join(format!("{id}.md"))
}

/// The document name `file` has, or `None` when its name is not one loomd would write.
fn document_name(file: &Path) -> Option<&str> {
    let name = file.file_name()?.to_str()?.strip_suffix(".md")?;
    valid_slug(name).then_some(name)
}

/// The files directly in `dir`, or none when there is no such directory.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    entries_in(dir)
        .into_iter()
        .filter(|path| path.is_file())
        .collect()
}

fn entries_in(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

/// Whose document a vault file is and which, read from its path.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Location<'a> {
    Task { id: &'a str, name: &'a str },
    Plan { slug: &'a str, name: &'a str },
}

/// The document `file` holds, or `None` when it is not one of a live task or plan. A `research.md`
/// among a task's documents is not one, since its research is elsewhere.
pub(super) fn locate<'a>(vault: &Path, file: &'a Path) -> Option<Location<'a>> {
    let path = file.strip_prefix(vault).ok()?;
    let dirs: Vec<&str> = path
        .parent()?
        .iter()
        .filter_map(|dir| dir.to_str())
        .collect();
    match dirs[..] {
        ["research"] if path.extension()? == "md" => Some(Location::Task {
            id: path.file_stem()?.to_str()?,
            name: RESEARCH,
        }),
        ["documents", "tasks", id] => document_name(path)
            .filter(|name| *name != RESEARCH)
            .map(|name| Location::Task { id, name }),
        ["documents", "plans", slug] => {
            document_name(path).map(|name| Location::Plan { slug, name })
        }
        _ => None,
    }
}

/// Every document file of the live tasks and plans.
pub(super) fn live_files(vault: &Path) -> Vec<PathBuf> {
    let documents = documents_dir(vault, false);
    let mut dirs = vec![vault.join("research")];
    dirs.extend(entries_in(&documents.join("tasks")));
    dirs.extend(entries_in(&documents.join("plans")));
    dirs.iter()
        .flat_map(|dir| files_in(dir))
        .filter(|file| locate(vault, file).is_some())
        .collect()
}

/// A directory that holds documents of an earlier plan `slug`, whose file is gone.
pub(super) fn left_by_plan(vault: &Path, slug: &str) -> Option<PathBuf> {
    [false, true]
        .map(|archived| documents_dir(vault, archived).join("plans").join(slug))
        .into_iter()
        .find(|dir| !entries_in(dir).is_empty())
}

/// How `changed` names the document `name`: `document:<name>`, so that none reads as a field of
/// the task or plan, and `research` as itself.
fn changed_name(name: &str) -> String {
    if name == RESEARCH {
        RESEARCH.to_owned()
    } else {
        format!("document:{name}")
    }
}

/// The text of a document, or `None` when there is none.
fn read_document(file: &Path) -> Result<Option<String>, RpcError> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The name of the document `comment` is on.
fn commented_document(comment: &Comment) -> &str {
    comment.document.as_deref().unwrap_or(RESEARCH)
}

/// The comments on the research, which are the ones a Task or Plan shows.
pub(super) fn on_research(comments: &[Comment]) -> Vec<&Comment> {
    comments
        .iter()
        .filter(|comment| commented_document(comment) == RESEARCH)
        .collect()
}

/// `comments` without the one with `id`, which must be on the document `name` of `owner`.
pub(super) fn without_comment(
    comments: &[Comment],
    owner: &Owner,
    name: &str,
    id: &str,
) -> Result<Vec<Comment>, RpcError> {
    let mut left = comments.to_vec();
    left.retain(|comment| comment.id != id || commented_document(comment) != name);
    if left.len() == comments.len() {
        return Err(RpcError::new(
            NOT_FOUND,
            format!("document {name} of {} has no comment {id}", owner.label()),
        ));
    }
    Ok(left)
}

/// `comment` with `start` and `end` where its snippet is in `text` now, and its `state`.
fn relocated_comment(comment: &Comment, text: Option<&str>) -> Value {
    let (mut start, mut end) = (comment.start, comment.end);
    let state = anchor::relocate(text, &comment.snippet, &mut start, &mut end);
    let mut value = serde_json::to_value(comment).expect("a comment serializes to JSON");
    value["start"] = json!(start);
    value["end"] = json!(end);
    value["state"] = json!(state);
    value
}

/// What a caller appends to a document.
#[derive(Deserialize)]
pub(super) struct Section {
    author: String,
    body: String,
    heading: Option<String>,
}

/// `text` with `section` below it: a heading, who wrote it and when, then its body.
fn with_section(mut text: String, section: Section) -> Result<String, RpcError> {
    let Section {
        author,
        body,
        heading,
    } = section;
    if heading.as_deref().is_some_and(|h| h.contains('\n')) {
        return Err(invalid("heading is one line"));
    }
    let at = now();
    let heading = heading.unwrap_or_else(|| at.clone());
    if !text.is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
    }
    let body = body.trim_end();
    text.push_str(&format!("## {heading}\n\n_{author}, {at}_\n\n{body}\n"));
    Ok(text)
}

/// What a caller says of lines `start..=end` of a document, whose text is `snippet`.
#[derive(Deserialize)]
pub(super) struct Remark {
    by: String,
    body: String,
    start: u32,
    end: u32,
    snippet: String,
}

/// The text a caller replaces in a document, and what replaces it.
#[derive(Deserialize)]
pub(super) struct Replacement {
    old: String,
    new: String,
}

/// `text`, which is `what`, with the one occurrence of `old` replaced.
fn with_replacement(text: &str, replacement: &Replacement, what: &str) -> Result<String, RpcError> {
    let Replacement { old, new } = replacement;
    let found = if old.is_empty() {
        0
    } else {
        text.matches(old).count()
    };
    if found != 1 {
        return Err(invalid(format!(
            "old occurs {found} times in {what}, not once"
        )));
    }
    Ok(text.replacen(old, new, 1))
}

impl State {
    /// Whether the task at `row` has a research file.
    pub(super) fn has_research(&self, row: &TaskRow) -> bool {
        is_plain_name(&row.meta.id)
            && research_file(&self.vault, &row.meta.id, row.archived).is_file()
    }

    /// The one task or plan that `key` is the id or slug of.
    fn find_owner(&self, key: &str) -> Result<Owner, RpcError> {
        let tasks = self
            .index
            .tasks_by_id(key)?
            .into_iter()
            .map(Owner::try_from);
        let plans = self
            .index
            .plans_by_slug(key)?
            .into_iter()
            .map(Owner::try_from);
        let mut owners: Vec<Owner> = tasks.chain(plans).collect::<Result<_, _>>()?;
        match owners.len() {
            0 => Err(RpcError::new(
                NOT_FOUND,
                format!("no task has id {key} and no plan has slug {key}"),
            )),
            1 => Ok(owners.remove(0)),
            _ => {
                let files: Vec<_> = owners
                    .iter()
                    .map(|owner| match owner {
                        Owner::Task(row) => row.file.display().to_string(),
                        Owner::Plan(row) => row.file.display().to_string(),
                    })
                    .collect();
                Err(RpcError::new(
                    DUPLICATE_ID,
                    format!("{key} names more than one file: {}", files.join(", ")),
                ))
            }
        }
    }

    /// As `find_owner`, refusing an archived one.
    fn writable_owner(&self, key: &str) -> Result<Owner, RpcError> {
        let owner = self.find_owner(key)?;
        if owner.archived() {
            return Err(RpcError::new(
                ARCHIVED,
                format!("{} is archived", owner.label()),
            ));
        }
        Ok(owner)
    }

    /// Replaces the owner's document `name` with `text`, then announces it.
    fn write_document(&mut self, owner: &Owner, name: &str, text: String) -> Result<(), RpcError> {
        let file = owner.file(&self.vault, name);
        let dir = file.parent().expect("a document has a directory");
        std::fs::create_dir_all(dir)?;
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        staged.write_all(text.as_bytes())?;
        staged.persist(&file).map_err(|e| e.error)?;
        self.seen_documents.insert(file, text);
        self.emit_document_changed(owner, name)
    }

    /// Sends `task.changed` or `plan.changed` naming the document `name`.
    pub(super) fn emit_document_changed(
        &mut self,
        owner: &Owner,
        name: &str,
    ) -> Result<(), RpcError> {
        let changed = changed_name(name);
        match owner {
            Owner::Task(row) => {
                self.emit_task_changed(&row.meta, &row.file, vec![changed], None)?;
            }
            Owner::Plan(row) => {
                let mut batch = Batch::default();
                batch.touch(self, &row.meta.slug)?.mark(&changed);
                self.finish(batch);
            }
        }
        Ok(())
    }

    /// Appends `section` to the owner's document `name`, creating it on first use.
    pub(super) fn append_section(
        &mut self,
        owner: &Owner,
        name: &str,
        section: Section,
    ) -> Result<(), RpcError> {
        let text = read_document(&owner.file(&self.vault, name))?.unwrap_or_default();
        self.write_document(owner, name, with_section(text, section)?)
    }

    /// Makes `replacement` in the owner's document `name`.
    pub(super) fn replace_text(
        &mut self,
        owner: &Owner,
        name: &str,
        replacement: &Replacement,
    ) -> Result<(), RpcError> {
        let text = read_document(&owner.file(&self.vault, name))?.unwrap_or_default();
        let what = format!("document {name} of {}", owner.label());
        self.write_document(owner, name, with_replacement(&text, replacement, &what)?)
    }

    /// The owner's document `name` as the protocol's Document shape.
    fn document_json(&self, owner: &Owner, name: &str) -> Result<Value, RpcError> {
        let file = owner.file(&self.vault, name);
        let text = read_document(&file)?;
        let comments = relocated_on(&owner.comments()?, name, text.as_deref());
        Ok(
            json!({"owner": owner.key(), "name": name, "file": file, "text": text,
                  "comments": comments, "archived": owner.archived()}),
        )
    }

    /// Adds to a Task or Plan its `research`, the file and whole text or null, the research's
    /// `comments` where their lines are now, and its `documents`: each name, with how many
    /// comments it has. A document deleted by hand is named until its comments are cleared.
    pub(super) fn add_documents(&self, value: &mut Value, owner: &Owner) -> Result<(), RpcError> {
        let comments = owner.comments()?;
        let file = owner.file(&self.vault, RESEARCH);
        let text = read_document(&file)?;
        value["comments"] = relocated_on(&comments, RESEARCH, text.as_deref());
        value["research"] = match text {
            Some(text) => json!({"file": file, "text": text}),
            None => Value::Null,
        };
        let mut documents: BTreeMap<String, usize> = owner
            .names(&self.vault)
            .into_iter()
            .map(|name| (name, 0))
            .collect();
        for comment in &comments {
            *documents
                .entry(commented_document(comment).to_owned())
                .or_default() += 1;
        }
        value["documents"] = documents
            .iter()
            .map(|(name, comments)| json!({"name": name, "comments": comments}))
            .collect();
        Ok(())
    }

    /// The comment `remark` makes on the owner's document `name`, checked but not stored.
    pub(super) fn new_comment(
        &mut self,
        owner: &Owner,
        name: &str,
        remark: Remark,
    ) -> Result<Comment, RpcError> {
        if remark.body.trim().is_empty() || remark.snippet.trim().is_empty() {
            return Err(invalid("a comment needs a body and a snippet"));
        }
        if !owner.file(&self.vault, name).is_file() {
            return Err(invalid(format!(
                "{} has no document {name} to comment on",
                owner.label()
            )));
        }
        Ok(Comment {
            id: self.next_id(),
            document: (name != RESEARCH).then(|| name.to_owned()),
            by: remark.by,
            at: now(),
            body: remark.body,
            start: remark.start,
            end: remark.end,
            snippet: remark.snippet,
        })
    }

    /// Moves the owner's documents to the archive one file at a time, so a move cut off part-way
    /// can be taken up again. It refuses to replace a file already there.
    pub(super) fn archive_documents(&mut self, owner: &Owner) -> Result<(), RpcError> {
        let from = owner.dir(&self.vault, false);
        let to = owner.dir(&self.vault, true);
        let mut moves: Vec<(PathBuf, PathBuf)> = files_in(&from)
            .into_iter()
            .map(|file| {
                let dest = to.join(file.file_name().expect("a listed file has a name"));
                (file, dest)
            })
            .collect();
        if let Owner::Task(row) = owner {
            let research = |archived| research_file(&self.vault, &row.meta.id, archived);
            moves.push((research(false), research(true)));
        }
        for (file, dest) in moves {
            if file.is_file() {
                self.move_document(&file, &dest)?;
            }
        }
        // Fails while something loomd does not move is left in it, which then stays where it is.
        let _ = std::fs::remove_dir(&from);
        Ok(())
    }

    fn move_document(&mut self, file: &Path, dest: &Path) -> Result<(), RpcError> {
        if dest.exists() {
            return Err(RpcError::new(
                ALREADY_EXISTS,
                format!(
                    "{} is already in the archive, so {} was not moved there",
                    dest.display(),
                    file.display()
                ),
            ));
        }
        std::fs::create_dir_all(dest.parent().expect("a document has a directory"))?;
        std::fs::rename(file, dest)?;
        self.seen_documents.remove(file);
        Ok(())
    }
}

/// The `comments` on the document `name`, moved to where their snippets are in `text`.
fn relocated_on(comments: &[Comment], name: &str, text: Option<&str>) -> Value {
    comments
        .iter()
        .filter(|comment| commented_document(comment) == name)
        .map(|comment| relocated_comment(comment, text))
        .collect()
}

/// Fails unless `name` can name a document, which also keeps its file in the owner's directory.
fn check_name(name: &str) -> Result<(), RpcError> {
    if valid_slug(name) {
        Ok(())
    } else {
        Err(invalid(format!("bad document name {name:?}")))
    }
}

#[derive(Deserialize)]
pub(super) struct GetParams {
    owner: String,
    name: String,
}

pub(super) fn get(state: &State, params: GetParams) -> Result<Value, RpcError> {
    let GetParams { owner, name } = params;
    check_name(&name)?;
    let owner = state.find_owner(&owner)?;
    let document = state.document_json(&owner, &name)?;
    if document["text"].is_null() && document["comments"] == json!([]) {
        return Err(RpcError::new(
            NOT_FOUND,
            format!("{} has no document {name}", owner.label()),
        ));
    }
    Ok(document)
}

#[derive(Deserialize)]
pub(super) struct AppendParams {
    owner: String,
    name: String,
    #[serde(flatten)]
    section: Section,
}

pub(super) fn append(state: &mut State, params: AppendParams) -> Result<Value, RpcError> {
    check_name(&params.name)?;
    let owner = state.writable_owner(&params.owner)?;
    state.append_section(&owner, &params.name, params.section)?;
    state.document_json(&owner, &params.name)
}

#[derive(Deserialize)]
pub(super) struct EditParams {
    owner: String,
    name: String,
    #[serde(flatten)]
    replacement: Replacement,
}

pub(super) fn edit(state: &mut State, params: EditParams) -> Result<Value, RpcError> {
    check_name(&params.name)?;
    let owner = state.writable_owner(&params.owner)?;
    state.replace_text(&owner, &params.name, &params.replacement)?;
    state.document_json(&owner, &params.name)
}

#[derive(Deserialize)]
pub(super) struct CommentParams {
    owner: String,
    name: String,
    #[serde(flatten)]
    remark: Remark,
}

pub(super) fn comment(state: &mut State, params: CommentParams) -> Result<Value, RpcError> {
    let CommentParams {
        owner,
        name,
        remark,
    } = params;
    check_name(&name)?;
    let owner = state.writable_owner(&owner)?;
    let comment = state.new_comment(&owner, &name, remark)?;
    match &owner {
        Owner::Task(row) => {
            state.comment_on_task(row, comment)?;
        }
        Owner::Plan(row) => state.comment_on_plan(row, comment)?,
    }
    state.document_json(&owner, &name)
}

#[derive(Deserialize)]
pub(super) struct CommentDoneParams {
    owner: String,
    name: String,
    comment: String,
}

pub(super) fn comment_done(
    state: &mut State,
    params: CommentDoneParams,
) -> Result<Value, RpcError> {
    let CommentDoneParams {
        owner,
        name,
        comment,
    } = params;
    check_name(&name)?;
    let owner = state.writable_owner(&owner)?;
    match &owner {
        Owner::Task(row) => {
            state.clear_task_comment(row, &name, &comment)?;
        }
        Owner::Plan(row) => state.clear_plan_comment(row, &name, &comment)?,
    }
    state.document_json(&owner, &name)
}
