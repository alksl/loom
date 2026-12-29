//! What a session follows, and what it is pushed for each of loomd's events, decided from the event
//! alone so that whoever has the event can ask.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::push::Push;

/// What the session is pushed besides its own worktree's new notes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follows {
    /// The worktree tops, besides the cwd's, whose new notes this session is pushed.
    #[serde(default)]
    pub worktrees: BTreeSet<PathBuf>,
    #[serde(default)]
    pub tasks: BTreeSet<Stream>,
}

/// A task stream `tasks_follow` subscribes to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "Value", try_from = "Value")]
pub enum Stream {
    NeedsTriage,
    Category(String),
    Plan(String),
    /// A repo's name, lowercased since a remote's URL can hold capitals and matching ignores case.
    Repo(String),
    /// A plan's revisions and its steps' unblocks, followed from claiming one of its steps.
    Revisions(String),
}

impl Stream {
    pub fn repo(repo: &str) -> Stream {
        Stream::Repo(repo.to_ascii_lowercase())
    }
}

impl From<Stream> for Value {
    fn from(stream: Stream) -> Value {
        match stream {
            Stream::NeedsTriage => json!({"needs_triage": true}),
            Stream::Category(category) => json!({"category": category}),
            Stream::Plan(plan) => json!({"plan": plan}),
            Stream::Repo(repo) => json!({"repo": repo}),
            Stream::Revisions(plan) => json!({"revisions": plan}),
        }
    }
}

/// The stream as a reader is told of it.
impl fmt::Display for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stream::NeedsTriage => write!(f, "tasks that need triage"),
            Stream::Category(category) => write!(f, "category {category}"),
            Stream::Plan(plan) => write!(f, "plan {plan}"),
            Stream::Repo(repo) => write!(f, "repo {repo}"),
            Stream::Revisions(plan) => write!(f, "revisions of plan {plan}"),
        }
    }
}

/// Reads a stream somebody can follow by name, which a claim's `revisions` is not.
impl TryFrom<Value> for Stream {
    type Error = String;

    fn try_from(value: Value) -> Result<Stream, String> {
        let mut fields = value.as_object().into_iter().flatten();
        let stream = match (fields.next(), fields.next()) {
            (Some((key, value)), None) => match (key.as_str(), value) {
                ("needs_triage", Value::Bool(true)) => Some(Stream::NeedsTriage),
                ("category", Value::String(category)) => Some(Stream::Category(category.clone())),
                ("plan", Value::String(plan)) => Some(Stream::Plan(plan.clone())),
                ("repo", Value::String(repo)) => Some(Stream::repo(repo)),
                _ => None,
            },
            _ => None,
        };
        stream.ok_or_else(|| {
            format!("{value} is no task stream: one has a category, a plan, a repo or needs_triage")
        })
    }
}

impl Follows {
    pub fn is_empty(&self) -> bool {
        self.worktrees.is_empty() && self.tasks.is_empty()
    }

    pub fn add(&mut self, more: Follows) {
        self.worktrees.extend(more.worktrees);
        self.tasks.extend(more.tasks);
    }

    pub fn remove(&mut self, less: &Follows) {
        self.worktrees.retain(|top| !less.worktrees.contains(top));
        self.tasks.retain(|stream| !less.tasks.contains(stream));
    }

    fn follows(&self, stream: Stream) -> bool {
        self.tasks.contains(&stream)
    }

    /// The repo of a task event, when it is followed by that name or another of its names.
    fn followed_repo<'a>(&self, params: &'a Value) -> Option<&'a str> {
        let repo = params["repo"].as_str()?;
        let others = params["repo_names"].as_array().into_iter().flatten();
        let mut names = std::iter::once(repo).chain(others.filter_map(Value::as_str));
        let is_followed = names.any(|name| self.follows(Stream::repo(name)));
        is_followed.then_some(repo)
    }

    /// The slugs of the plans followed by claiming one of their steps.
    pub fn claimed_plans(&self) -> BTreeSet<String> {
        self.tasks
            .iter()
            .filter_map(|stream| match stream {
                Stream::Revisions(plan) => Some(plan.clone()),
                _ => None,
            })
            .collect()
    }

    /// The slugs of the plans followed by name. A claim follows only a plan's revisions, and does
    /// not count.
    pub fn plans(&self) -> BTreeSet<String> {
        self.tasks
            .iter()
            .filter_map(|stream| match stream {
                Stream::Plan(plan) => Some(plan.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Who pushes are for.
pub struct Reader<'a> {
    pub follows: &'a Follows,
    /// The directories whose worktrees' notes are its own.
    pub dirs: &'a [PathBuf],
    /// The name it changes plans by, whose revisions it is not told of.
    pub session: Option<&'a str>,
}

/// What `reader` is pushed for an event of loomd's: new notes in its own worktree, a followed one or
/// a followed plan's, and events in a followed task stream. It goes by what the event says alone.
pub fn pushes(method: &str, params: &Value, reader: &Reader) -> Vec<Push> {
    let follows = reader.follows;
    let push = match method {
        "note.added" => note_push(params, reader),
        "plan.changed" => return plan_pushes(params, reader),
        "plan.commented" => plan_commented_push(params, follows),
        _ => task_push(method, params, follows),
    };
    push.into_iter().collect()
}

/// The one push for a new note, when it is in the reader's worktree, a followed one, or one that an
/// open or doing step of a followed plan points at. It names every such step.
fn note_push(note: &Value, reader: &Reader) -> Option<Push> {
    let worktree = Path::new(note["repo"]["worktree"].as_str().unwrap_or_default());
    let steps = followed_steps(note, &reader.follows.plans());
    if reader.dirs.iter().any(|dir| dir.starts_with(worktree)) {
        Some(noted_push(note, None, &steps))
    } else if reader.follows.worktrees.contains(worktree) || !steps.is_empty() {
        Some(noted_push(note, Some(worktree), &steps))
    } else {
        None
    }
}

/// The steps of `plans` that loomd says point at the worktree of `note`.
fn followed_steps(note: &Value, plans: &BTreeSet<String>) -> Vec<Value> {
    let steps = note["steps"].as_array().into_iter().flatten();
    let is_followed =
        |step: &&Value| matches!(step["plan"].as_str(), Some(plan) if plans.contains(plan));
    steps.filter(is_followed).cloned().collect()
}

/// The push for a task or plan event in a stream the session follows: a task that needs triage, a
/// task added or triaged into a followed category, a task added to a followed repo, a change to its
/// claim or documents or a request on it, a change to a step of a followed plan, or a task becoming
/// unblocked. An event matching several streams is pushed once, and a new task's needs_triage is
/// not pushed beside its add.
fn task_push(method: &str, params: &Value, followed: &Follows) -> Option<Push> {
    let follows = |stream| followed.follows(stream);
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match method {
        "task.needs_triage" if follows(Stream::NeedsTriage) => {
            if params["added"] == true && added_push(params, followed).is_some() {
                return None;
            }
            let content = format!(
                "Task {} needs triage: {}",
                text(&params["id"]),
                describe(params)
            );
            let meta = json!({"kind": "task", "event": "needs_triage", "id": params["id"]});
            Some(Push { content, meta })
        }
        "task.added" => added_push(params, followed),
        "task.requested" => {
            let repo = followed.followed_repo(params)?;
            Some(requested_push(params, repo))
        }
        "task.commented" => {
            let repo = followed.followed_repo(params)?;
            let id = text(&params["id"]);
            Some(commented_push(
                params,
                format!("Task {id} in {repo}"),
                json!({"kind": "task", "id": id, "repo": repo}),
            ))
        }
        "task.changed" => {
            let changed: Vec<&str> = params["changed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let gone = params["deleted"] == true || params["archived"] == true;
            let id = text(&params["id"]);
            if let Some(plan) = params["plan"].as_str()
                && follows(Stream::Plan(plan.to_owned()))
                && (gone || !changed.is_empty())
            {
                return Some(change_push(
                    params,
                    format!("Step {id} of plan {plan}"),
                    &changed,
                    json!({"plan": plan}),
                ));
            }
            let heard = ["status", "claimed_by", "worktree", "category"]
                .iter()
                .any(|field| changed.contains(field))
                || changed.iter().any(|field| document(field).is_some());
            if let Some(repo) = followed.followed_repo(params)
                && (gone || heard)
            {
                let mut meta = json!({"repo": repo});
                if changed.contains(&"category")
                    && let Some(category) = params["category"].as_str()
                {
                    meta["category"] = json!(category);
                }
                return Some(change_push(
                    params,
                    format!("Task {id} in {repo}"),
                    &changed,
                    meta,
                ));
            }
            if !changed.contains(&"category") {
                return None;
            }
            let category = params["category"].as_str()?;
            if !follows(Stream::Category(category.to_owned())) {
                return None;
            }
            let content = format!(
                "Task {id} was triaged into category {category}: {}",
                describe(params)
            );
            let meta = json!({"kind": "task", "event": "changed", "id": id,
                              "category": category});
            Some(Push { content, meta })
        }
        "task.unblocked" => {
            let id = text(&params["id"]);
            // A claim follows only the revisions stream, which offers just the steps left to take.
            let unclaimed = params["claimed_by"].is_null();
            let (what, meta) = if let Some(plan) = params["plan"].as_str()
                && (follows(Stream::Plan(plan.to_owned()))
                    || (unclaimed && follows(Stream::Revisions(plan.to_owned()))))
            {
                (format!("Step {id} of plan {plan}"), json!({"plan": plan}))
            } else {
                let repo = followed.followed_repo(params)?;
                (format!("Task {id} in {repo}"), json!({"repo": repo}))
            };
            Some(unblocked_push(params, what, meta))
        }
        _ => None,
    }
}

/// The push for a new task of a followed repo, or else of a followed category.
fn added_push(task: &Value, followed: &Follows) -> Option<Push> {
    let follows = |stream| followed.follows(stream);
    let id = task["id"].as_str().unwrap_or_default();
    if let Some(repo) = followed.followed_repo(task) {
        let mut meta = json!({"kind": "task", "event": "added", "id": id, "repo": repo});
        if let Some(category) = task["category"].as_str() {
            meta["category"] = json!(category);
        }
        let mut heading = format!("New task {id} in {repo}");
        if task["needs_triage"] == true {
            meta["needs_triage"] = json!("true");
            heading += ", which needs triage";
        }
        return Some(Push {
            content: format!("{heading}: {}", describe(task)),
            meta,
        });
    }
    let category = task["category"].as_str()?;
    follows(Stream::Category(category.to_owned())).then(|| Push {
        content: format!("New task {id} in category {category}: {}", describe(task)),
        meta: json!({"kind": "task", "event": "added", "id": id, "category": category}),
    })
}

/// The pushes for a `plan.changed` of a plan whose stream or revisions are followed: its new
/// revision, unless the reader made it, and, on the plan stream only, a change to one of its
/// documents and its becoming completable.
fn plan_pushes(params: &Value, reader: &Reader) -> Vec<Push> {
    let Some(slug) = params["slug"].as_str() else {
        return vec![];
    };
    let plan = reader.follows.follows(Stream::Plan(slug.to_owned()));
    let revisions = reader.follows.follows(Stream::Revisions(slug.to_owned()));
    if !plan && !revisions {
        return vec![];
    }
    let changed: Vec<&str> = params["changed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut pushes = Vec::new();
    let is_own = params["by"].is_string() && params["by"].as_str() == reader.session;
    if changed.contains(&"revision") && !is_own {
        pushes.push(revised_push(slug, params, &changed));
    }
    if plan {
        pushes.extend(
            changed
                .iter()
                .filter_map(|field| Some(plan_document_push(slug, field, document(field)?))),
        );
    }
    if plan && params["completable"] == true && changed.contains(&"progress") {
        let content = format!(
            "Plan {slug} is completable: every step is done or dropped. Confirm it with \
             plan_complete, then archive it into a doc with plan_archive.\n"
        );
        let meta = json!({"kind": "plan", "event": "completable", "slug": slug});
        pushes.push(Push { content, meta });
    }
    pushes
}

/// The push for a comment on a document of a plan whose stream is followed.
fn plan_commented_push(params: &Value, followed: &Follows) -> Option<Push> {
    let slug = params["slug"].as_str()?;
    let stream = Stream::Plan(slug.to_owned());
    followed.follows(stream).then(|| {
        commented_push(
            params,
            format!("Plan {slug}"),
            json!({"kind": "plan", "slug": slug}),
        )
    })
}

/// The document a `changed` entry names, or `None` for a field.
fn document(changed: &str) -> Option<&str> {
    match changed {
        "research" => Some(changed),
        _ => changed.strip_prefix("document:"),
    }
}

/// A change to the document `name` of the plan `slug`, which its event names as `changed`.
fn plan_document_push(slug: &str, changed: &str, name: &str) -> Push {
    let content = format!("Plan {slug}: its document {name} changed. Read it with document_get.\n");
    let meta = json!({"kind": "plan", "event": "changed", "slug": slug, "changed": changed});
    Push { content, meta }
}

/// A new revision of the plan `slug`, naming what the `changed` fields amount to and each new step.
fn revised_push(slug: &str, params: &Value, changed: &[&str]) -> Push {
    let revision = &params["revision"];
    let mut what = Vec::new();
    if ["title", "body", "repos", "doc"]
        .iter()
        .any(|field| changed.contains(field))
    {
        what.push("overview");
    }
    if changed.contains(&"goal") {
        what.push("goal");
    }
    if changed.contains(&"steps") {
        what.push("steps");
    }
    if changed.contains(&"replies") {
        what.push("a decision");
    }
    let mut content = format!(
        "Plan {slug} is at revision {revision}: {}. Re-read it with plan_get before your next \
         step.\n",
        what.join(", ")
    );
    let mut meta = json!({"kind": "plan", "event": "revised", "slug": slug,
                          "revision": revision.to_string()});
    let mut new_steps = Vec::new();
    for step in params["new_steps"].as_array().into_iter().flatten() {
        let id = step["id"].as_str().unwrap_or_default();
        let title = quote(step["title"].as_str().unwrap_or_default());
        content += &format!("New step {id} {title}\n");
        new_steps.push(id);
    }
    if !new_steps.is_empty() {
        meta["steps"] = json!(new_steps.join(","));
    }
    Push { content, meta }
}

/// A change to a task in a followed stream, introduced by `what`: where it stands now, and what
/// changed. `meta` names the stream it came by, and any category the task was just triaged into.
fn change_push(params: &Value, what: String, changed: &[&str], mut meta: Value) -> Push {
    let id = params["id"].as_str().unwrap_or_default();
    let status = params["status"].as_str().unwrap_or_default();
    let mut content = what;
    if let Some(title) = params["title"].as_str() {
        content += &format!(", \"{title}\",");
    }
    if params["deleted"] == true {
        content += " was deleted.\n";
    } else if params["archived"] == true {
        content += " was archived.\n";
    } else {
        content += &format!(" is {status}");
        if let Some(by) = params["claimed_by"].as_str() {
            content += &format!(", claimed by {by}");
        }
        if let Some(category) = meta["category"].as_str() {
            content += &format!(", triaged into category {category}");
        }
        if params["blocked"] == true {
            let ids: Vec<&str> = params["blocked_by"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            content += &format!(", blocked by {}", ids.join(", "));
        }
        content += &format!(".\nChanged: {}\n", changed.join(", "));
    }
    meta["kind"] = json!("task");
    meta["event"] = json!("changed");
    meta["id"] = json!(id);
    meta["status"] = json!(status);
    meta["changed"] = json!(changed.join(","));
    Push { content, meta }
}

/// A task whose last open blocker just closed, introduced by `what`, so the session can claim it.
fn unblocked_push(task: &Value, what: String, mut meta: Value) -> Push {
    let mut content = what;
    if let Some(title) = task["title"].as_str() {
        content += &format!(", \"{title}\",");
    }
    content += " is unblocked: every task it waits on is done or dropped.";
    match task["claimed_by"].as_str() {
        Some(by) => content += &format!(" It is claimed by {by}.\n"),
        None => content += " Take it with task_claim if it is yours to work.\n",
    }
    meta["kind"] = json!("task");
    meta["event"] = json!("unblocked");
    meta["id"] = task["id"].clone();
    Push { content, meta }
}

/// A request on `task`, a task of the followed `repo`: who asks and what, then the task.
fn requested_push(task: &Value, repo: &str) -> Push {
    let id = task["id"].as_str().unwrap_or_default();
    let request = &task["request"];
    let by = request["by"].as_str().unwrap_or("unknown");
    let mut content = format!("Task {id} in {repo} has a request from {by}");
    match request["body"].as_str().filter(|body| !body.is_empty()) {
        Some(body) => content += &format!(": {body}\n"),
        None => content += ".\n",
    }
    content += &format!("\n{}", describe(task));
    let meta = json!({"kind": "task", "event": "requested", "id": id, "repo": repo});
    Push { content, meta }
}

/// A comment on a document of `owner`, a Task or Plan introduced by `what`: who wrote it, the lines
/// and their text, then the comment. `meta` names the owner and the stream it came by.
fn commented_push(owner: &Value, what: String, mut meta: Value) -> Push {
    let title = owner["title"].as_str().unwrap_or_default();
    let comment = &owner["comment"];
    let id = comment["id"].as_str().unwrap_or_default();
    let by = comment["by"].as_str().unwrap_or("unknown");
    let (start, end) = (&comment["start"], &comment["end"]);
    let on = match comment["document"].as_str() {
        Some(name) => format!("document {name}"),
        None => "research".to_owned(),
    };
    let mut content = format!(
        "{what}, \"{title}\", has a comment, {id}, from {by} on lines {start}-{end} of its \
         {on}:\n\n"
    );
    for line in comment["snippet"].as_str().unwrap_or_default().lines() {
        content += &format!("> {line}\n");
    }
    content += &format!("\n{}\n", comment["body"].as_str().unwrap_or_default());
    meta["event"] = json!("commented");
    meta["comment"] = comment["id"].clone();
    if let Some(name) = comment["document"].as_str() {
        meta["document"] = json!(name);
    }
    Push { content, meta }
}

/// A task's title, then where it came from and how it is triaged, then its body when known.
fn describe(task: &Value) -> String {
    let mut out = format!("{}\n", task["title"].as_str().unwrap_or_default());
    for field in ["source", "url", "repo", "worktree", "plan", "priority"] {
        if let Some(value) = task[field].as_str() {
            out += &format!("{field}: {value}\n");
        }
    }
    let tags: Vec<&str> = task["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !tags.is_empty() {
        out += &format!("tags: {}\n", tags.join(", "));
    }
    if let Some(category) = task["category"].as_str() {
        let by = task["triage"]["by"].as_str().unwrap_or("unknown");
        out += &format!("category: {category} (by {by}");
        if let Some(confidence) = task["triage"]["confidence"].as_f64() {
            out += &format!(", confidence {confidence}");
        }
        out += ")\n";
    }
    if let Some(body) = task["body"].as_str().filter(|body| !body.is_empty()) {
        out += &format!("\n{body}");
    }
    out
}

/// The push for a newly added note: the note as a reader wants it, with the fields a client needs
/// to find it again in `meta`.
/// `from` is the worktree the note is in, or `None` for the session's own, and `steps` are the
/// steps of followed plans that point there.
fn noted_push(note: &Value, from: Option<&Path>, steps: &[Value]) -> Push {
    let anchor = &note["anchor"];
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut meta = json!({"id": note["id"]});
    let mut location = String::new();
    if let Some(path) = anchor["path"].as_str() {
        meta["path"] = json!(path);
        location = path.to_owned();
    }
    if let (Some(start), Some(end)) = (anchor["start"].as_u64(), anchor["end"].as_u64()) {
        meta["start"] = json!(start.to_string());
        meta["end"] = json!(end.to_string());
        location += &format!(":{start}-{end}");
    }
    if let Some(rev) = anchor["rev"].as_str() {
        let what = if location.is_empty() {
            "commit message of"
        } else {
            " at"
        };
        location += &format!("{what} {rev} \"{}\"", text(&anchor["subject"]));
    }
    let mut content = format!("Review note {} on {location}", text(&note["id"]));
    if let Some(worktree) = from {
        meta["worktree"] = json!(worktree);
        // With steps, the session may follow only their plan.
        let which = if steps.is_empty() {
            "followed worktree"
        } else {
            "worktree"
        };
        content += &format!(" in the {which} {}", worktree.display());
    }
    content.push('\n');
    if !steps.is_empty() {
        let ids: Vec<&str> = steps
            .iter()
            .filter_map(|step| step["id"].as_str())
            .collect();
        let plans: BTreeSet<&str> = steps
            .iter()
            .filter_map(|step| step["plan"].as_str())
            .collect();
        meta["step"] = json!(ids.join(","));
        meta["plan"] = json!(plans.into_iter().collect::<Vec<_>>().join(","));
    }
    for step in steps {
        content += &format!(
            "For step {} {} of the followed plan {}\n",
            text(&step["id"]),
            quote(&text(&step["title"])),
            text(&step["plan"]),
        );
    }
    if let Some(snippet) = anchor["snippet"].as_str() {
        content += &format!("\n```\n{snippet}");
        if !snippet.ends_with('\n') {
            content.push('\n');
        }
        content += "```\n";
    }
    content += &format!("\n{}", text(&note["body"]));
    Push { content, meta }
}

/// Text somebody else wrote, as one JSON-quoted line: whitespace runs flattened to a space and
/// cut at 120 characters, so it cannot pose as context.
pub fn quote(text: &str) -> String {
    serde_json::to_string(&flat(text, 120)).expect("a string serializes")
}

/// `text` on one line, its whitespace runs flattened to a space, cut at `most` characters.
pub fn flat(text: &str, most: usize) -> String {
    let mut flat = String::new();
    for c in text.chars() {
        if !(c.is_whitespace() && flat.ends_with(' ')) {
            flat.push(if c.is_whitespace() { ' ' } else { c });
        }
    }
    if flat.chars().count() > most {
        flat = flat.chars().take(most).collect::<String>() + "…";
    }
    flat
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes_a_task_event_to_a_follow_of_any_name_of_its_repo() {
        let event = json!({"id": "1", "title": "Cart", "repo": "Shop", "repo_names": ["Acme/Shop"],
                           "changed": ["status"], "status": "done", "category": null});
        for method in [
            "task.added",
            "task.changed",
            "task.commented",
            "task.requested",
            "task.unblocked",
        ] {
            for (name, count) in [("shop", 1), ("acme/shop", 1), ("acme/till", 0)] {
                let follows = Follows {
                    tasks: [Stream::repo(name)].into(),
                    ..Follows::default()
                };
                let reader = Reader {
                    follows: &follows,
                    dirs: &[],
                    session: None,
                };

                let pushed = pushes(method, &event, &reader);

                assert_eq!(pushed.len(), count, "{method} for {name}");
                assert!(pushed.iter().all(|push| push.meta["repo"] == "Shop"));
            }
        }
    }
}
