//! `loom mcp`: the stdio MCP server Claude spawns per session, bridging to loomd.
//!
//! It keeps no state beyond its loomd connection, the name it claims tasks as, where its cwd is,
//! and what the session follows. Tools forward to protocol methods. The bridge subscribes to every
//! event, and pushes as a `notifications/claude/channel` notification each new note in the
//! session's worktree or one it follows, and each task event in a task stream it follows. When
//! loomd is down, tools fail naming the socket and the next call reconnects.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, CustomNotification, Implementation, ProtocolVersion,
    ServerCapabilities, ServerConfig, ServerNotification,
};
use rmcp::service::{Peer, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::signal::unix::{SignalKind, signal};

use crate::anchor;
use crate::client::Client;
use crate::daemon::repo;
use crate::note::Anchor;
use crate::paths;

/// Serves MCP on stdin and stdout until the client goes away.
pub fn run(socket: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Runtime::new()?;
    let cwd = std::env::current_dir()?;
    let place = Place::of(&cwd);
    let bridge = Bridge {
        inner: Arc::new(Inner {
            socket: paths::socket(socket).map_err(|e| e.to_string()),
            session: session(&cwd, &place),
            place,
            cwd,
            followed: Arc::new(Mutex::new(Follows::default())),
            conn: Mutex::new(None),
            peer: OnceLock::new(),
            runtime: runtime.handle().clone(),
        }),
        tool_router: Bridge::tool_router(),
    };
    // Subscribe before the handshake, so a note added just after it is not missed. A failure is
    // reported by the first tool call instead.
    let _ = bridge.inner.client();
    let served = runtime.block_on(async {
        // Installed before the handshake, so a client that stops the server with SIGINT or
        // SIGTERM instead of closing stdin still gets its claims released.
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let service = bridge.clone().serve(rmcp::transport::stdio()).await?;
        let _ = bridge.inner.peer.set(service.peer().clone());
        let current = lock(&bridge.inner.conn).clone();
        if let Some(client) = current {
            bridge.inner.forward(&client);
        }
        tokio::select! {
            waited = service.waiting() => { waited?; }
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    });
    bridge.inner.release_claims();
    // After a signal the stdin reader is still blocked in a read, and a plain drop would wait on
    // it.
    runtime.shutdown_background();
    served
}

/// `claude-<a fresh ULID>@<the cwd's worktree top>`, the `by` of this session's claims.
fn session(cwd: &Path, place: &Place) -> String {
    let top = place.worktree.as_deref().unwrap_or(cwd);
    format!("claude-{}@{}", ulid::Ulid::generate(), top.display())
}

/// The repo and worktree the session's cwd is in, read once at start.
struct Place {
    /// `<owner>/<name>`, or `None` without a remote or outside git.
    repo: Option<String>,
    /// The worktree's top, canonicalized, or `None` outside git.
    worktree: Option<PathBuf>,
    main: bool,
}

impl Place {
    /// Where `task` says it belongs, when that is not here: its worktree, or with none its repo.
    /// A claimed task is left to loomd, which re-grants it to its holder and names it to others.
    fn elsewhere(&self, task: &Value) -> Option<String> {
        if task["claimed_by"].is_string() {
            return None;
        }
        if let Some(worktree) = task["worktree"].as_str() {
            let worktree = Path::new(worktree);
            let worktree = worktree
                .canonicalize()
                .unwrap_or_else(|_| worktree.to_owned());
            return match &self.worktree {
                Some(mine) if *mine == worktree => None,
                Some(mine) => Some(format!(
                    "worktree {}, and this session is in {}",
                    worktree.display(),
                    mine.display()
                )),
                None => Some(format!(
                    "worktree {}, and this session is in no git worktree",
                    worktree.display()
                )),
            };
        }
        let repo = task["repo"].as_str()?;
        match &self.repo {
            Some(mine) if mine.eq_ignore_ascii_case(repo) => None,
            Some(mine) => Some(format!("repo {repo}, and this session is in {mine}")),
            None => Some(format!("repo {repo}, and this session has no repo")),
        }
    }

    fn of(cwd: &Path) -> Place {
        match repo::info(cwd) {
            Ok(info) => Place {
                repo: info.repo,
                worktree: Some(info.worktree),
                main: info.main,
            },
            Err(_) => Place {
                repo: None,
                worktree: None,
                main: false,
            },
        }
    }
}

#[derive(Clone)]
pub struct Bridge {
    inner: Arc<Inner>,
    tool_router: ToolRouter<Bridge>,
}

struct Inner {
    socket: Result<PathBuf, String>,
    cwd: PathBuf,
    /// The `by` this session claims tasks as.
    session: String,
    place: Place,
    followed: Arc<Mutex<Follows>>,
    conn: Mutex<Option<Arc<Client>>>,
    /// Set once the MCP handshake is done; events are forwarded only after that.
    peer: OnceLock<Peer<RoleServer>>,
    runtime: tokio::runtime::Handle,
}

/// What the session is pushed besides its own worktree's new notes.
#[derive(Default)]
struct Follows {
    /// The worktree tops, besides the cwd's, whose new notes this session is pushed.
    worktrees: BTreeSet<PathBuf>,
    tasks: BTreeSet<Stream>,
}

/// A task stream `tasks_follow` subscribes to.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Stream {
    NeedsTriage,
    Category(String),
    Plan(String),
    /// An `<owner>/<name>`, lowercased since GitHub keeps capitals and matching ignores case.
    Repo(String),
}

impl Stream {
    fn repo(repo: &str) -> Stream {
        Stream::Repo(repo.to_ascii_lowercase())
    }

    fn json(&self) -> Value {
        match self {
            Stream::NeedsTriage => json!({"needs_triage": true}),
            Stream::Category(category) => json!({"category": category}),
            Stream::Plan(plan) => json!({"plan": plan}),
            Stream::Repo(repo) => json!({"repo": repo}),
        }
    }
}

impl Follows {
    fn tasks_json(&self) -> Value {
        Value::Array(self.tasks.iter().map(Stream::json).collect())
    }
}

impl Inner {
    /// The open connection to loomd, subscribed to every note, connecting if there is none.
    fn client(&self) -> Result<Arc<Client>, String> {
        let mut conn = lock(&self.conn);
        if let Some(client) = conn.as_ref().filter(|c| !c.is_closed()) {
            return Ok(Arc::clone(client));
        }
        let socket = self.socket.as_ref().map_err(Clone::clone)?;
        let client = Arc::new(Client::connect(socket).map_err(|e| e.to_string())?);
        client
            .call("subscribe", json!({}))
            .map_err(|e| e.to_string())?;
        self.forward(&client);
        *conn = Some(Arc::clone(&client));
        Ok(client)
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client()?
            .call(method, params)
            .map_err(|e| e.to_string())
    }

    /// Turns `client`'s events into channel notifications, once there is a peer: new notes in the
    /// cwd's worktree or a followed one, and events in a followed task stream.
    fn forward(&self, client: &Arc<Client>) {
        let Some(peer) = self.peer.get().cloned() else {
            return;
        };
        let Some(events) = client.events() else {
            return;
        };
        let runtime = self.runtime.clone();
        let cwd = self.cwd.clone();
        let followed = Arc::clone(&self.followed);
        // Weak, so a connection loomd has dropped is not kept open by its own reader.
        let client = Arc::downgrade(client);
        std::thread::spawn(move || {
            // The task the previous event pushed as added, whose own needs_triage follows it.
            let mut announced: Option<Value> = None;
            for event in events {
                let previous = announced.take();
                let pushed = if event["method"] == "note.added" {
                    note_push(&event["params"], &cwd, &followed)
                } else {
                    task_push(&event, &followed, &client, previous.as_ref())
                };
                let Some(pushed) = pushed else { continue };
                if event["method"] == "task.added" {
                    announced = Some(event["params"]["id"].clone());
                }
                let notification = ServerNotification::CustomNotification(pushed);
                if runtime
                    .block_on(peer.send_notification(notification))
                    .is_err()
                {
                    return;
                }
            }
        });
    }

    /// Releases every task this session holds, as it ends.
    fn release_claims(&self) {
        let Ok(held) = self.call("task.list", json!({"claimed_by": self.session})) else {
            return;
        };
        for task in held.as_array().into_iter().flatten() {
            let _ = self.call(
                "task.release",
                json!({"id": task["id"], "by": self.session}),
            );
        }
    }

    /// The top of the worktree containing `dir`, or the cwd's when `dir` is `None`.
    fn worktree(&self, dir: Option<&Path>) -> Result<PathBuf, String> {
        repo::info(dir.unwrap_or(&self.cwd))
            .map(|info| info.worktree)
            .map_err(|e| e.to_string())
    }
}

/// The channel notification for a new note in the cwd's worktree or a followed one.
fn note_push(note: &Value, cwd: &Path, followed: &Mutex<Follows>) -> Option<CustomNotification> {
    let worktree = Path::new(note["repo"]["worktree"].as_str().unwrap_or_default());
    if cwd.starts_with(worktree) {
        Some(channel(note, None))
    } else if lock(followed).worktrees.contains(worktree) {
        Some(channel(note, Some(worktree)))
    } else {
        None
    }
}

/// The channel notification for a task or plan event in a stream the session follows: a task
/// that needs triage, a task added or triaged into a followed category, a task added to a followed
/// repo, a change to its claim or research or a request on it, a change to a step of a followed
/// plan, or a followed plan becoming completable. An event matching several streams is pushed
/// once, and a task's needs_triage is not pushed right after its `announced` add.
fn task_push(
    event: &Value,
    followed: &Mutex<Follows>,
    client: &Weak<Client>,
    announced: Option<&Value>,
) -> Option<CustomNotification> {
    let params = &event["params"];
    let follows = |stream: Stream| lock(followed).tasks.contains(&stream);
    let get = |id: &Value| client.upgrade()?.call("task.get", json!({"id": id})).ok();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match event["method"].as_str()? {
        "task.needs_triage" if follows(Stream::NeedsTriage) && announced != Some(&params["id"]) => {
            let content = format!(
                "Task {} needs triage: {}",
                text(&params["id"]),
                describe(params)
            );
            let meta = json!({"kind": "task", "event": "needs_triage", "id": params["id"]});
            Some(push(content, meta))
        }
        "task.added" => {
            if let Some(repo) = params["repo"].as_str()
                && follows(Stream::repo(repo))
            {
                let mut meta = json!({"kind": "task", "event": "added", "id": params["id"],
                                      "repo": repo});
                if let Some(category) = params["category"].as_str() {
                    meta["category"] = json!(category);
                }
                let mut heading = format!("New task {} in {repo}", text(&params["id"]));
                if params["needs_triage"] == true {
                    meta["needs_triage"] = json!("true");
                    heading += ", which needs triage";
                }
                return Some(push(format!("{heading}: {}", describe(params)), meta));
            }
            let category = params["category"].as_str()?;
            if !follows(Stream::Category(category.to_owned())) {
                return None;
            }
            let content = format!(
                "New task {} in category {category}: {}",
                text(&params["id"]),
                describe(params)
            );
            let meta = json!({"kind": "task", "event": "added", "id": params["id"],
                              "category": category});
            Some(push(content, meta))
        }
        "task.requested" => {
            let repo = params["repo"].as_str()?;
            follows(Stream::repo(repo)).then(|| requested_push(params, repo))
        }
        "task.commented" => {
            let repo = params["repo"].as_str()?;
            follows(Stream::repo(repo)).then(|| commented_push(params, repo))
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
                    get(&params["id"]).as_ref(),
                    json!({"plan": plan}),
                ));
            }
            let heard = ["status", "claimed_by", "worktree", "category", "research"]
                .iter()
                .any(|field| changed.contains(field));
            if let Some(repo) = params["repo"].as_str()
                && follows(Stream::repo(repo))
                && (gone || heard)
            {
                let task = get(&params["id"]);
                let mut meta = json!({"repo": repo});
                if changed.contains(&"category")
                    && let Some(category) = task.as_ref().and_then(|t| t["category"].as_str())
                {
                    meta["category"] = json!(category);
                }
                return Some(change_push(
                    params,
                    format!("Task {id} in {repo}"),
                    &changed,
                    task.as_ref(),
                    meta,
                ));
            }
            if !changed.contains(&"category") {
                return None;
            }
            let task = get(&params["id"])?;
            let category = task["category"].as_str()?;
            if !follows(Stream::Category(category.to_owned())) {
                return None;
            }
            let content = format!(
                "Task {} was triaged into category {category}: {}",
                text(&task["id"]),
                describe(&task)
            );
            let meta = json!({"kind": "task", "event": "changed", "id": task["id"],
                              "category": category});
            Some(push(content, meta))
        }
        "plan.changed" => {
            let slug = params["slug"].as_str()?;
            let progressed = params["changed"]
                .as_array()
                .is_some_and(|changed| changed.contains(&json!("progress")));
            if params["completable"] != true || !progressed || !follows(Stream::Plan(slug.into())) {
                return None;
            }
            let content = format!(
                "Plan {slug} is completable: every step is done or dropped. Confirm it with \
                 plan_complete, then archive it into a doc with plan_archive.\n"
            );
            let meta = json!({"kind": "plan", "event": "completable", "slug": slug});
            Some(push(content, meta))
        }
        _ => None,
    }
}

/// A change to a task in a followed stream, introduced by `what`: where it stands now, and what
/// changed. `task` is the task as it is now, or `None` when it could not be read, as after a
/// delete. `meta` names the stream it came by, and any category the task was just triaged into.
fn change_push(
    params: &Value,
    what: String,
    changed: &[&str],
    task: Option<&Value>,
    mut meta: Value,
) -> CustomNotification {
    let id = params["id"].as_str().unwrap_or_default();
    let status = params["status"].as_str().unwrap_or_default();
    let mut content = what;
    if let Some(title) = task.and_then(|task| task["title"].as_str()) {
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
        if let Some(task) = task.filter(|task| task["blocked"] == true) {
            let ids: Vec<&str> = task["blocked_by"]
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
    push(content, meta)
}

/// A request on `task`, a task of the followed `repo`: who asks and what, then the task.
fn requested_push(task: &Value, repo: &str) -> CustomNotification {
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
    push(content, meta)
}

/// A comment on the research of `task`, a task of the followed `repo`: who wrote it, the lines and
/// their text, then the comment.
fn commented_push(task: &Value, repo: &str) -> CustomNotification {
    let id = task["id"].as_str().unwrap_or_default();
    let title = task["title"].as_str().unwrap_or_default();
    let comment = &task["comment"];
    let by = comment["by"].as_str().unwrap_or("unknown");
    let (start, end) = (&comment["start"], &comment["end"]);
    let mut content = format!(
        "Task {id} in {repo}, \"{title}\", has a comment from {by} on lines {start}-{end} of \
         its research:\n\n"
    );
    for line in comment["snippet"].as_str().unwrap_or_default().lines() {
        content += &format!("> {line}\n");
    }
    content += &format!("\n{}\n", comment["body"].as_str().unwrap_or_default());
    let meta = json!({"kind": "task", "event": "commented", "id": id, "repo": repo,
                      "comment": comment["id"]});
    push(content, meta)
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

fn push(content: String, meta: Value) -> CustomNotification {
    CustomNotification::new(
        "notifications/claude/channel",
        Some(json!({"content": content, "meta": meta})),
    )
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ListArgs {
    /// Any directory in the worktree; defaults to this session's
    worktree: Option<PathBuf>,
    /// List every worktree's notes, each with its `repo` and `worktree`, instead of one worktree's
    #[serde(default)]
    all: bool,
    /// Only notes on this repo-relative path
    path: Option<String>,
    status: Option<StatusArg>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct IdArgs {
    id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ClaimArgs {
    id: String,
    /// The user agreed to take here a task that names another worktree or repo
    #[serde(default)]
    confirmed: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ReplyArgs {
    id: String,
    /// The reply, as markdown
    body: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct ResearchArgs {
    id: String,
    /// The findings, as markdown
    body: String,
    /// The section's heading, one line [default: the time it is written]
    #[serde(skip_serializing_if = "Option::is_none")]
    heading: Option<String>,
    /// Who found this out, so a subagent can name itself [default: claude]
    #[serde(default = "claude")]
    author: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct ResearchEditArgs {
    id: String,
    /// The text to replace, which must occur exactly once in the research file
    old: String,
    /// What replaces it
    new: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct CommentDoneArgs {
    id: String,
    /// The comment's id
    comment: String,
}

fn claude() -> String {
    "claude".to_owned()
}

#[derive(Deserialize, schemars::JsonSchema)]
struct StatusArgs {
    id: String,
    status: StatusArg,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum StatusArg {
    Open,
    Addressed,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct FollowArgs {
    /// Any directory in the worktree
    worktree: PathBuf,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct RefreshArgs {
    /// Any directory in the worktree; defaults to this session's
    worktree: Option<PathBuf>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct TasksListArgs {
    /// Statuses to list: open, doing, done, dropped [default: open and doing]
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    /// A plan's slug
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// `<owner>/<name>`
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// A worktree's top, matched exactly
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claimed_by: Option<String>,
    /// Only claimed tasks, or with false only unclaimed ones
    #[serde(skip_serializing_if = "Option::is_none")]
    claimed: Option<bool>,
    /// Only tasks that need triage, or with false only those that don't
    #[serde(skip_serializing_if = "Option::is_none")]
    needs_triage: Option<bool>,
    /// Only tasks with a pending request, or with false only those without one
    #[serde(skip_serializing_if = "Option::is_none")]
    requested: Option<bool>,
    /// Only tasks with comments on their research, or with false only those without
    #[serde(skip_serializing_if = "Option::is_none")]
    commented: Option<bool>,
    /// List archived tasks instead
    #[serde(skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct TaskAddArgs {
    title: String,
    /// Markdown
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    /// open, doing, done or dropped [default: open]
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// `<owner>/<name>`
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// Any directory in the task's git worktree
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<PathBuf>,
    /// A name from the vault's categories.toml
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    /// low, normal, high or urgent [default: normal]
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<String>,
    /// The slug of the plan this task is a step of
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    /// The id of the step in the same plan this task is under
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// Ids of tasks this one waits on
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_by: Option<Vec<String>>,
}

/// `task_set`'s fields. A key left out keeps its value.
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct TaskSetArgs {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// Markdown, replacing the body
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    /// open, doing, done or dropped; open, done and dropped clear the claim
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// `<owner>/<name>`
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// Any directory in the task's git worktree
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<PathBuf>,
    /// A name from the vault's categories.toml; recorded as triaged by Claude
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    /// Replaces the list
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    /// low, normal, high or urgent
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<String>,
    /// The slug of the plan this task is a step of
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    /// The id of the step in the same plan this task is under
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// Ids of tasks this one waits on
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_by: Option<Vec<String>>,
}

/// A new step of a plan.
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct StepArgs {
    title: String,
    /// Markdown, for detail that outgrows the title
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    /// low, normal, high or urgent
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<String>,
    /// `<owner>/<name>`
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    /// Any directory in the step's git worktree
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_by: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct PlansListArgs {
    /// Statuses to list: proposed, in_progress, completed, archived [default: all but archived]
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Vec<String>>,
    /// Only plans touching this `<owner>/<name>`
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
}

/// The task streams `tasks_follow` and `tasks_unfollow` take; at least one.
#[derive(Deserialize, schemars::JsonSchema)]
struct TasksFollowArgs {
    /// Tasks added with this category, or triaged into it later
    category: Option<String>,
    /// Every task that comes to need triage
    #[serde(default)]
    needs_triage: bool,
    /// A plan's slug: each change to one of its steps, and when it becomes completable
    plan: Option<String>,
    /// `true` for this session's repo, or an `<owner>/<name>`, matched ignoring case: tasks added
    /// to it, requests on them, and changes to their status, claim, worktree, category or research,
    /// deletion or archiving
    repo: Option<RepoArg>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RepoArg {
    Own(bool),
    Named(String),
}

impl TasksFollowArgs {
    /// The streams named, with `repo: true` read as `own`.
    fn streams(self, own: Option<&str>) -> Result<Vec<Stream>, String> {
        let mut streams = Vec::new();
        if self.needs_triage {
            streams.push(Stream::NeedsTriage);
        }
        streams.extend(self.category.map(Stream::Category));
        streams.extend(self.plan.map(Stream::Plan));
        match self.repo {
            Some(RepoArg::Own(true)) => {
                let own =
                    own.ok_or("this session has no repo: its cwd has no owner/name remote")?;
                streams.push(Stream::repo(own));
            }
            Some(RepoArg::Named(repo)) => streams.push(Stream::repo(&repo)),
            Some(RepoArg::Own(false)) | None => {}
        }
        if streams.is_empty() {
            return Err("name a stream: category, needs_triage, plan or repo".to_owned());
        }
        Ok(streams)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SlugArgs {
    slug: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
struct PlanAddArgs {
    /// Lowercase words joined by hyphens, at most 64 bytes
    slug: String,
    title: String,
    /// The overview, as markdown
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    /// The `<owner>/<name>` repos the plan touches
    #[serde(skip_serializing_if = "Option::is_none")]
    repos: Option<Vec<String>>,
    /// The absolute path its doc goes to when archived [default: the vault's docs/<slug>.md]
    #[serde(skip_serializing_if = "Option::is_none")]
    doc: Option<PathBuf>,
    /// The top-level steps, in order
    #[serde(default, skip_serializing)]
    steps: Vec<StepArgs>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct PlanExpandArgs {
    slug: String,
    /// The id of the step to add children to; the top level when left out
    parent: Option<String>,
    /// The new steps, in order
    steps: Vec<StepArgs>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct PlanArchiveArgs {
    slug: String,
    /// The doc's markdown, distilled from the overview and the decisions in the replies
    body: String,
}

/// `args` as params, recording a category given as Claude's triage.
fn params(args: impl Serialize) -> Value {
    let mut params = serde_json::to_value(args).expect("tool arguments serialize");
    if params["category"].is_string() {
        params["triage"] = json!({"by": "claude"});
    }
    params
}

fn steps(steps: Vec<StepArgs>) -> Value {
    Value::Array(steps.into_iter().map(params).collect())
}

#[tool_router]
impl Bridge {
    #[tool(
        description = "List review notes in a worktree, or with `all` in every worktree, oldest \
                       first."
    )]
    async fn notes_list(&self, Parameters(args): Parameters<ListArgs>) -> ToolResult {
        self.blocking(move |inner| {
            if !args.all {
                let worktree = inner.worktree(args.worktree.as_deref())?;
                let params =
                    json!({"worktree": worktree, "path": args.path, "status": args.status});
                return inner.call("note.list", params);
            }
            if args.worktree.is_some() {
                return Err("pass `all` or `worktree`, not both".to_owned());
            }
            let mut entries = inner.call(
                "note.list",
                json!({"path": args.path, "status": args.status}),
            )?;
            for entry in entries.as_array_mut().into_iter().flatten() {
                entry["repo"] = json!(repo_slug(entry));
            }
            Ok(entries)
        })
        .await
    }

    #[tool(
        description = "Also push this session the new notes of the worktree containing a \
                       directory. Returns the followed worktrees."
    )]
    async fn notes_follow(&self, Parameters(args): Parameters<FollowArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let worktree = repo::info(&args.worktree)
                .map_err(|e| {
                    let dir = args.worktree.display();
                    format!("{dir} is not in a git worktree: {e}")
                })?
                .worktree;
            let mut followed = lock(&inner.followed);
            followed.worktrees.insert(worktree);
            Ok(json!(followed.worktrees))
        })
        .await
    }

    #[tool(
        description = "Stop pushing this session the new notes of a followed worktree. Returns \
                       the followed worktrees."
    )]
    async fn notes_unfollow(&self, Parameters(args): Parameters<FollowArgs>) -> ToolResult {
        self.blocking(move |inner| {
            // A worktree deleted since it was followed can still be unfollowed by its top.
            let worktree = repo::info(&args.worktree)
                .map(|info| info.worktree)
                .unwrap_or(args.worktree);
            let mut followed = lock(&inner.followed);
            followed.worktrees.remove(&worktree);
            Ok(json!(followed.worktrees))
        })
        .await
    }

    #[tool(
        description = "Get a note, with the code now at its anchor under `now`: the anchor \
                       relocated by its snippet, and the lines it covers."
    )]
    async fn note_get(&self, Parameters(args): Parameters<IdArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let note = inner.call("note.get", json!({"id": args.id}))?;
            let now = now(&note);
            Ok(json!({"note": note, "now": now}))
        })
        .await
    }

    #[tool(description = "Append a reply from Claude to a note.")]
    async fn note_reply(&self, Parameters(args): Parameters<ReplyArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let params = json!({"id": args.id, "author": "claude", "body": args.body});
            inner.call("note.reply", params)
        })
        .await
    }

    #[tool(description = "Set a note's status to open or addressed.")]
    async fn note_set_status(&self, Parameters(args): Parameters<StatusArgs>) -> ToolResult {
        self.blocking(move |inner| {
            inner.call(
                "note.set_status",
                json!({"id": args.id, "status": args.status}),
            )
        })
        .await
    }

    #[tool(
        description = "Relocate every note's anchor in a worktree, returning the notes that \
                       changed and any that failed."
    )]
    async fn notes_refresh(&self, Parameters(args): Parameters<RefreshArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let worktree = inner.worktree(args.worktree.as_deref())?;
            inner.call("note.refresh", json!({"worktree": worktree}))
        })
        .await
    }

    #[tool(
        description = "List tasks, oldest first: open and doing unless `status` says otherwise. \
                       Each filter left out matches everything."
    )]
    async fn tasks_list(&self, Parameters(args): Parameters<TasksListArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.list", params(args)))
            .await
    }

    #[tool(
        description = "Push this session a task stream: tasks that come to need triage, tasks \
                       added or triaged into a category, the changes to a plan's steps and its \
                       becoming completable, or a repo's new tasks, the requests on them and \
                       changes to their claim or research. Returns the followed streams."
    )]
    async fn tasks_follow(&self, Parameters(args): Parameters<TasksFollowArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let streams = args.streams(inner.place.repo.as_deref())?;
            let mut followed = lock(&inner.followed);
            followed.tasks.extend(streams);
            Ok(followed.tasks_json())
        })
        .await
    }

    #[tool(description = "Stop pushing this session a task stream. Returns the followed streams.")]
    async fn tasks_unfollow(&self, Parameters(args): Parameters<TasksFollowArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let streams = args.streams(inner.place.repo.as_deref())?;
            let mut followed = lock(&inner.followed);
            for stream in &streams {
                followed.tasks.remove(stream);
            }
            Ok(followed.tasks_json())
        })
        .await
    }

    #[tool(
        description = "Get a task, with its body, its replies, any pending `request`, and under \
                       `research` the text of its research file."
    )]
    async fn task_get(&self, Parameters(args): Parameters<IdArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.get", json!({"id": args.id})))
            .await
    }

    #[tool(description = "Add a task. A category given is recorded as triaged by Claude.")]
    async fn task_add(&self, Parameters(args): Parameters<TaskAddArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.add", params(args)))
            .await
    }

    #[tool(
        description = "Change a task's fields: a key left out keeps its value. Setting a \
                       category records it as triaged by Claude."
    )]
    async fn task_set(&self, Parameters(args): Parameters<TaskSetArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.set", params(args)))
            .await
    }

    #[tool(
        description = "Claim a task for this session, which moves it to doing. Fails naming the \
                       holder when someone else has claimed it. A task whose worktree or repo is \
                       not this session's is claimed only with `confirmed`, once the user agrees."
    )]
    async fn task_claim(&self, Parameters(args): Parameters<ClaimArgs>) -> ToolResult {
        self.blocking(move |inner| {
            if !args.confirmed {
                let task = inner.call("task.get", json!({"id": args.id}))?;
                if let Some(place) = inner.place.elsewhere(&task) {
                    return Err(format!(
                        "Not claimed: task {} belongs to {place}. Ask the user whether to take it \
                         here, and call task_claim again with `confirmed: true` if they agree.",
                        args.id
                    ));
                }
            }
            inner.call("task.claim", json!({"id": args.id, "by": inner.session}))
        })
        .await
    }

    #[tool(description = "Release this session's claim on a task, moving it back to open.")]
    async fn task_release(&self, Parameters(args): Parameters<IdArgs>) -> ToolResult {
        self.blocking(move |inner| {
            inner.call("task.release", json!({"id": args.id, "by": inner.session}))
        })
        .await
    }

    #[tool(description = "Mark a task done, which clears its claim.")]
    async fn task_done(&self, Parameters(args): Parameters<IdArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.set", json!({"id": args.id, "status": "done"})))
            .await
    }

    #[tool(description = "Append a reply from Claude to a task.")]
    async fn task_reply(&self, Parameters(args): Parameters<ReplyArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let params = json!({"id": args.id, "author": "claude", "body": args.body});
            inner.call("task.reply", params)
        })
        .await
    }

    #[tool(
        description = "Append findings about a task to its research file, as a section under \
                       `heading`. Findings go here, not in a reply."
    )]
    async fn task_research(&self, Parameters(args): Parameters<ResearchArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.research", json!(args)))
            .await
    }

    #[tool(
        description = "Change text in a task's research file in place: replace `old`, which must \
                       occur exactly once, with `new`. Answer a comment on the research this way."
    )]
    async fn task_research_edit(
        &self,
        Parameters(args): Parameters<ResearchEditArgs>,
    ) -> ToolResult {
        self.blocking(move |inner| inner.call("task.research_edit", json!(args)))
            .await
    }

    #[tool(description = "Clear a comment on a task's research, once the research answers it.")]
    async fn task_comment_done(&self, Parameters(args): Parameters<CommentDoneArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.comment_done", json!(args)))
            .await
    }

    #[tool(description = "Clear a task's pending request, once it has been answered.")]
    async fn task_request_done(&self, Parameters(args): Parameters<IdArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("task.set", json!({"id": args.id, "request": null})))
            .await
    }

    #[tool(
        description = "List plans, oldest first, with their progress: every status but archived \
                       unless `status` says otherwise."
    )]
    async fn plans_list(&self, Parameters(args): Parameters<PlansListArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("plan.list", params(args)))
            .await
    }

    #[tool(
        description = "Get a plan: its overview, replies, progress, and the tree of steps with \
                       their status, claims and blockers."
    )]
    async fn plan_get(&self, Parameters(args): Parameters<SlugArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("plan.get", json!({"slug": args.slug})))
            .await
    }

    #[tool(description = "Add a proposed plan with its top-level steps.")]
    async fn plan_add(&self, Parameters(args): Parameters<PlanAddArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let mut params = params(&args);
            params["steps"] = steps(args.steps);
            inner.call("plan.add", params)
        })
        .await
    }

    #[tool(
        description = "Add steps to a proposed or in-progress plan, as children of `parent` or \
                       at the top level."
    )]
    async fn plan_expand(&self, Parameters(args): Parameters<PlanExpandArgs>) -> ToolResult {
        self.blocking(move |inner| {
            let mut params = json!({"slug": args.slug, "steps": steps(args.steps)});
            if let Some(parent) = args.parent {
                params["parent"] = json!(parent);
            }
            inner.call("plan.expand", params)
        })
        .await
    }

    #[tool(description = "Start a proposed plan, which makes its tasks claimable.")]
    async fn plan_start(&self, Parameters(args): Parameters<SlugArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("plan.start", json!({"slug": args.slug})))
            .await
    }

    #[tool(
        description = "Complete an in-progress plan whose tasks are all done or dropped, as its \
                       `completable` suggests."
    )]
    async fn plan_complete(&self, Parameters(args): Parameters<SlugArgs>) -> ToolResult {
        self.blocking(move |inner| inner.call("plan.complete", json!({"slug": args.slug})))
            .await
    }

    #[tool(
        description = "Archive a completed plan: write `body` as its doc, then move the plan \
                       and its tasks to the archive. Returns the plan, its `doc` the path written."
    )]
    async fn plan_archive(&self, Parameters(args): Parameters<PlanArchiveArgs>) -> ToolResult {
        self.blocking(move |inner| {
            inner.call(
                "plan.archive",
                json!({"slug": args.slug, "body": args.body}),
            )
        })
        .await
    }
}

type ToolResult = Result<CallToolResult, ErrorData>;

impl Bridge {
    /// Who this session is and where, for the session to read at start.
    fn instructions(&self) -> String {
        let inner = &self.inner;
        let place = &inner.place;
        let mut out = format!("This loom session is {}.\n", inner.session);
        out += &format!("Repository: {}.\n", place.repo.as_deref().unwrap_or("none"));
        let Some(worktree) = &place.worktree else {
            return out;
        };
        let which = if place.main {
            "the repository's main worktree"
        } else {
            "a linked worktree, not the main one"
        };
        out + &format!("Worktree: {}, {which}.\n", worktree.display())
    }

    /// Runs `f` off the async runtime, since the loomd client blocks, and wraps its result as the
    /// tool's JSON text or a tool error.
    async fn blocking(
        &self,
        f: impl FnOnce(&Inner) -> Result<Value, String> + Send + 'static,
    ) -> ToolResult {
        let inner = Arc::clone(&self.inner);
        let result = tokio::task::spawn_blocking(move || f(&inner))
            .await
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(match result {
            Ok(value) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
        })
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        let mut experimental = rmcp::model::ExperimentalCapabilities::new();
        experimental.insert("claude/channel".to_owned(), Default::default());
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_experimental_with(experimental)
                .build(),
        )
        .with_server_info(Implementation::new("loom", env!("CARGO_PKG_VERSION")))
        .with_instructions(self.instructions())
    }

    // Channels need a session-based revision: without `initialize` there is no unsolicited push.
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::known_up_to(
            &ProtocolVersion::LATEST_WITH_INITIALIZE,
        ))
    }
}

/// The note's anchor relocated in its worktree now, and the code it covers there: the lines of
/// a range, the whole file of a file anchor, or the commit message of a message anchor. Nothing
/// is written; `notes_refresh` does that.
fn now(note: &Value) -> Value {
    let worktree = Path::new(note["repo"]["worktree"].as_str().unwrap_or_default());
    let relocated = serde_json::from_value::<Anchor>(note["anchor"].clone())
        .map_err(|e| e.to_string())
        .and_then(|a| anchor::refresh(&a, worktree).map_err(|e| e.to_string()));
    match relocated {
        Ok(relocated) => json!({"anchor": relocated, "code": code_at(&relocated, worktree)}),
        Err(error) => json!({"error": error}),
    }
}

fn code_at(at: &Anchor, worktree: &Path) -> Option<String> {
    match at {
        Anchor::Range {
            path,
            start,
            end,
            rev,
            ..
        } => {
            let text = match rev {
                None => std::fs::read_to_string(worktree.join(path)).ok()?,
                Some(rev) => anchor::show_file(worktree, rev, path).ok()??,
            };
            anchor::lines(&text, *start, *end)
        }
        Anchor::File { path, rev, .. } => anchor::show_file(worktree, rev, path).ok()?,
        Anchor::Message { rev, .. } => anchor::message(worktree, rev).ok(),
    }
}

/// The vault's name for an entry's repo: the `notes/<repo-slug>/` directory its file is in.
fn repo_slug(entry: &Value) -> Option<&str> {
    Path::new(entry["file"].as_str()?)
        .parent()?
        .file_name()?
        .to_str()
}

/// The channel notification for a newly added note: the note as a reader wants it, with the
/// fields a client needs to find it again in `meta`. Meta keys are snake_case, and values strings.
/// `from` is the followed worktree the note is in, or `None` for the session's own.
fn channel(note: &Value, from: Option<&Path>) -> CustomNotification {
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
        content += &format!(" in the followed worktree {}", worktree.display());
    }
    content.push('\n');
    if let Some(snippet) = anchor["snippet"].as_str() {
        content += &format!("\n```\n{snippet}");
        if !snippet.ends_with('\n') {
            content.push('\n');
        }
        content += "```\n";
    }
    content += &format!("\n{}", text(&note["body"]));
    push(content, meta)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
