//! `loom mcp`: the stdio MCP server Claude spawns per session, bridging to loomd.
//!
//! It keeps no state beyond its loomd connection and the worktrees the session follows. Tools
//! forward to protocol methods. The bridge subscribes to every note, and a `note.added` event for
//! a note in the session's worktree, or in one it follows, becomes a `notifications/claude/channel`
//! notification. When loomd is down, tools fail naming the socket and the next call reconnects.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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

use crate::anchor;
use crate::client::Client;
use crate::daemon::repo;
use crate::note::Anchor;
use crate::paths;

/// Serves MCP on stdin and stdout until the client goes away.
pub fn run(socket: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Runtime::new()?;
    let bridge = Bridge {
        inner: Arc::new(Inner {
            socket: paths::socket(socket).map_err(|e| e.to_string()),
            cwd: std::env::current_dir()?,
            followed: Arc::new(Mutex::new(BTreeSet::new())),
            conn: Mutex::new(None),
            peer: OnceLock::new(),
            runtime: runtime.handle().clone(),
        }),
        tool_router: Bridge::tool_router(),
    };
    // Subscribe before the handshake, so a note added just after it is not missed. A failure is
    // reported by the first tool call instead.
    let _ = bridge.inner.client();
    runtime.block_on(async {
        let service = bridge.clone().serve(rmcp::transport::stdio()).await?;
        let _ = bridge.inner.peer.set(service.peer().clone());
        let current = lock(&bridge.inner.conn).clone();
        if let Some(client) = current {
            bridge.inner.forward(&client);
        }
        service.waiting().await?;
        Ok(())
    })
}

#[derive(Clone)]
pub struct Bridge {
    inner: Arc<Inner>,
    tool_router: ToolRouter<Bridge>,
}

struct Inner {
    socket: Result<PathBuf, String>,
    cwd: PathBuf,
    /// The worktree tops, besides the cwd's, whose new notes this session is pushed.
    followed: Arc<Mutex<BTreeSet<PathBuf>>>,
    conn: Mutex<Option<Arc<Client>>>,
    /// Set once the MCP handshake is done; events are forwarded only after that.
    peer: OnceLock<Peer<RoleServer>>,
    runtime: tokio::runtime::Handle,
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

    /// Turns `client`'s `note.added` events in the cwd's worktree or a followed one into channel
    /// notifications, once there is a peer.
    fn forward(&self, client: &Client) {
        let Some(peer) = self.peer.get().cloned() else {
            return;
        };
        let Some(events) = client.events() else {
            return;
        };
        let runtime = self.runtime.clone();
        let cwd = self.cwd.clone();
        let followed = Arc::clone(&self.followed);
        std::thread::spawn(move || {
            for event in events {
                if event["method"] != "note.added" {
                    continue;
                }
                let note = &event["params"];
                let worktree = Path::new(note["repo"]["worktree"].as_str().unwrap_or_default());
                let from = if cwd.starts_with(worktree) {
                    None
                } else if lock(&followed).contains(worktree) {
                    Some(worktree)
                } else {
                    continue;
                };
                let notification = ServerNotification::CustomNotification(channel(note, from));
                if runtime
                    .block_on(peer.send_notification(notification))
                    .is_err()
                {
                    return;
                }
            }
        });
    }

    /// The top of the worktree containing `dir`, or the cwd's when `dir` is `None`.
    fn worktree(&self, dir: Option<&Path>) -> Result<PathBuf, String> {
        repo::info(dir.unwrap_or(&self.cwd))
            .map(|info| info.worktree)
            .map_err(|e| e.to_string())
    }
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
struct ReplyArgs {
    id: String,
    /// The reply, as markdown
    body: String,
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
            followed.insert(worktree);
            Ok(json!(*followed))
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
            followed.remove(&worktree);
            Ok(json!(*followed))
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
}

type ToolResult = Result<CallToolResult, ErrorData>;

impl Bridge {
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
    CustomNotification::new(
        "notifications/claude/channel",
        Some(json!({"content": content, "meta": meta})),
    )
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
