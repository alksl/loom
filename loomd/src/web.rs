//! `loom web`: the vault as read-only pages on this machine, asked from loomd over its socket.

mod address;
mod board;
mod connection;
mod graph;
mod layout;
mod live;
mod markdown;
mod notes;
mod pages;
mod repos;
mod text;
mod vault;

use std::any::Any;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::runtime::Handle;

use crate::paths;
use address::Address;
use board::{Board, Filters, HomePage};
use connection::Connection;
use graph::{Graph, GraphPage};
use live::Live;
use notes::{Notes, NotesPage};
use pages::{
    Detail, ErrorPage, Panel, Plan, PlanEntry, PlanPage, PlansPage, Steps, Task, TaskPage, View,
};
use vault::Vault;

pub const PORT: u16 = 7717;

/// Only this server's own files, none of them inline, and no framing.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                   connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

const JAVASCRIPT: &str = "text/javascript; charset=utf-8";

type Page = Result<Response, Failure>;

tokio::task_local! {
    /// The version of the vault that the page being made will show, for the layout to carry.
    static VERSION: String;
}

/// Why a page cannot be shown.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("{0}")]
    NotFound(String),
    #[error("loomd cannot be reached: {0}. This page loads by itself once loomd is back.")]
    Unreachable(String),
    #[error("loomd answered with an error: {0}")]
    Loomd(String),
}

/// Serves the pages until the process is stopped.
pub fn run(socket: Option<PathBuf>, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let socket = paths::socket(socket)?;
    tokio::runtime::Runtime::new()?.block_on(serve(socket, port))
}

async fn serve(socket: PathBuf, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let listener = listen(port).await?;
    println!("http://{}", listener.local_addr()?);
    let live = Arc::new(Live::new());
    let router = router(Arc::new(Connection::new(socket.clone())), &live);
    let runtime = Handle::current();
    std::thread::spawn(move || live.follow(&Arc::new(Connection::new(socket)), &runtime));
    Ok(axum::serve(listener, router).await?)
}

async fn listen(port: u16) -> Result<TcpListener, String> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|e| match e.kind() {
            ErrorKind::AddrInUse => {
                format!("port {port} is already in use; choose another with --port")
            }
            _ => format!("cannot listen on port {port}: {e}"),
        })
}

fn router(loomd: Arc<Connection>, live: &Arc<Live>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/graph", get(graph))
        .route("/plans", get(plans))
        .route("/plans/{slug}", get(plan))
        .route("/plans/{slug}/graph", get(plan_graph))
        .route("/tasks/{id}", get(task))
        .route("/notes", get(notes))
        .route("/events", get(events).with_state(Arc::clone(live)))
        .route("/static/style.css", get(style))
        .route("/static/icon.svg", get(icon))
        .route("/static/htmx.js", get(htmx))
        .route("/static/board.js", get(board_script))
        .route("/static/live.js", get(live_script))
        .route("/static/news.js", get(news_worker))
        .fallback(unknown_address)
        .layer(middleware::from_fn_with_state(Arc::clone(live), stamp))
        .with_state(loomd)
        // Last, so that it wraps the static files, the fallback and every refused method too.
        .layer(middleware::from_fn(guard))
}

/// Answers only requests addressed to this machine, since any website can send a request to a
/// local port, and adds the headers every response carries.
async fn guard(request: Request, next: Next) -> Response {
    let mut response = if is_local(request.headers()) {
        next.run(request).await
    } else {
        let message = "loom web answers only requests to 127.0.0.1 or localhost\n";
        (StatusCode::FORBIDDEN, message).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Reads the version before the page asks loomd for anything, so that a change in between leaves
/// the page with an old one.
async fn stamp(State(live): State<Arc<Live>>, request: Request, next: Next) -> Response {
    VERSION.scope(live.version(), next.run(request)).await
}

/// Whether the one `Host` header names this machine, with or without a port.
fn is_local(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    let Ok(host) = host.to_str() else {
        return false;
    };
    let name = match host.split_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        Some(_) => return false,
        None => host,
    };
    name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
}

async fn home(State(loomd): State<Arc<Connection>>, Query(mut filters): Query<Filters>) -> Page {
    filters.repo = repos::chosen(&loomd, filters.repo).await?;
    let (vault, task) = tokio::try_join!(Vault::load(&loomd), open_task(&loomd, &filters.task))?;
    let address = Address::Board {
        path: "/".to_owned(),
        filters: filters.clone(),
    };
    let panel = task.map(|task| Panel::new(&filters.task, task, &vault, &address));
    render(&HomePage::new(&vault, &filters, address, panel))
}

async fn graph(State(loomd): State<Arc<Connection>>, Query(mut filters): Query<Filters>) -> Page {
    filters.repo = repos::chosen(&loomd, filters.repo).await?;
    let (vault, task) = tokio::try_join!(Vault::load(&loomd), open_task(&loomd, &filters.task))?;
    let address = Address::Board {
        path: "/graph".to_owned(),
        filters: filters.clone(),
    };
    let panel = task.map(|task| Panel::new(&filters.task, task, &vault, &address));
    render(&GraphPage::new(&vault, &filters, address, panel))
}

/// The task a board's address opens, if any. One that cannot be read is told in the panel, so that
/// the board still shows.
async fn open_task(
    loomd: &Arc<Connection>,
    id: &str,
) -> Result<Option<Result<Task, String>>, Failure> {
    if id.is_empty() {
        return Ok(None);
    }
    match loomd.call("task.get", json!({"id": id})).await {
        Ok(task) => Ok(Some(Ok(task))),
        Err(Failure::Unreachable(message)) => Err(Failure::Unreachable(message)),
        Err(failure) => Ok(Some(Err(failure.to_string()))),
    }
}

async fn plans(State(loomd): State<Arc<Connection>>) -> Page {
    let every_status = json!({"status": ["proposed", "in_progress", "completed", "archived"]});
    let plans: Vec<PlanEntry> = loomd.call("plan.list", every_status).await?;
    render(&PlansPage::new(plans))
}

async fn plan(
    State(loomd): State<Arc<Connection>>,
    Path(slug): Path<String>,
    Query(asked): Query<Filters>,
) -> Page {
    plan_page(&loomd, &slug, &asked.task, View::Board).await
}

async fn plan_graph(
    State(loomd): State<Arc<Connection>>,
    Path(slug): Path<String>,
    Query(asked): Query<Filters>,
) -> Page {
    plan_page(&loomd, &slug, &asked.task, View::Graph).await
}

async fn plan_page(loomd: &Arc<Connection>, slug: &str, open: &str, view: View) -> Page {
    let plan = loomd.call::<Plan>("plan.get", json!({"slug": slug}));
    let (plan, vault, task) = tokio::try_join!(plan, Vault::load(loomd), open_task(loomd, open))?;
    let address = view.of_plan(slug, open);
    render(&PlanPage {
        plan,
        steps: match view {
            View::Board => Steps::Board(Board::of_plan(&vault, slug, address.clone())),
            View::Graph => Steps::Graph(Graph::of_plan(&vault, slug, address.clone())),
        },
        views: [View::Board, View::Graph].map(|v| (v, v.of_plan(slug, open).task(open))),
        view,
        dropped: vault.dropped_steps(slug),
        panel: task.map(|task| Panel::new(open, task, &vault, &address)),
        address,
    })
}

async fn task(State(loomd): State<Arc<Connection>>, Path(id): Path<String>) -> Page {
    let task = loomd.call::<Task>("task.get", json!({"id": id}));
    let (task, vault) = tokio::try_join!(task, Vault::load(&loomd))?;
    render(&TaskPage {
        detail: Detail::new(task, &vault),
        address: Address::Pages,
    })
}

async fn notes(
    State(loomd): State<Arc<Connection>>,
    Query(mut filters): Query<notes::Filters>,
) -> Page {
    filters.repo = repos::chosen(&loomd, filters.repo).await?;
    let notes = Notes::load(&loomd).await?;
    render(&NotesPage::new(&notes, &filters))
}

async fn events(State(live): State<Arc<Live>>) -> impl IntoResponse {
    live.listen()
}

async fn style() -> Response {
    asset("text/css; charset=utf-8", include_str!("web/style.css"))
}

async fn icon() -> Response {
    asset("image/svg+xml", include_str!("web/icon.svg"))
}

async fn htmx() -> Response {
    asset(JAVASCRIPT, include_str!("../assets/htmx/htmx.min.js"))
}

async fn board_script() -> Response {
    asset(JAVASCRIPT, include_str!("web/board.js"))
}

async fn live_script() -> Response {
    asset(JAVASCRIPT, include_str!("web/live.js"))
}

async fn news_worker() -> Response {
    asset(JAVASCRIPT, include_str!("web/news.js"))
}

async fn unknown_address(uri: Uri) -> Failure {
    Failure::NotFound(format!("There is no page at {}.", uri.path()))
}

/// A file built into the binary.
fn asset(content_type: &'static str, body: &'static str) -> Response {
    ([(CONTENT_TYPE, content_type)], body).into_response()
}

fn render(page: &impl Template) -> Page {
    Ok(html(page, VERSION.get()))
}

/// The page as text, saying that it was made from `version` of the vault.
fn text(page: &impl Template, version: String) -> askama::Result<String> {
    page.render_with_values(&("version", &version as &dyn Any))
}

fn html(page: &impl Template, version: String) -> Response {
    match text(page, version) {
        Ok(text) => Html(text).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, title) = match self {
            Failure::NotFound(_) => (StatusCode::NOT_FOUND, "Not found"),
            Failure::Unreachable(_) => (StatusCode::SERVICE_UNAVAILABLE, "loomd is away"),
            Failure::Loomd(_) => (StatusCode::BAD_GATEWAY, "loomd failed"),
        };
        // Nothing says when a page that failed would load, so it never counts as current.
        let version = match self {
            Failure::NotFound(_) => VERSION.get(),
            _ => String::new(),
        };
        let message = self.to_string();
        (status, html(&ErrorPage { title, message }, version)).into_response()
    }
}
