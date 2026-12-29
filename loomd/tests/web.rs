//! `loom web` against a real loomd: the pages, and what the server refuses.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use common::{Client, Daemon, Repo, git, list_as_shop};

/// A running `loom web`, on a port the system chose.
struct Web {
    child: Child,
    address: String,
}

struct Response {
    status: u16,
    head: String,
    body: String,
}

impl Web {
    fn start(socket: &Path) -> Web {
        let mut child = web(socket, "0").stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line
            .trim()
            .strip_prefix("http://")
            .unwrap_or_else(|| panic!("not an address: {line:?}"))
            .to_owned();
        Web { child, address }
    }

    fn get(&self, path: &str) -> Response {
        self.send("GET", path, &[&self.address])
    }

    /// The page at `path`, which must load.
    fn page(&self, path: &str) -> String {
        let response = self.get(path);
        assert_eq!(response.status, 200, "{path}: {}", response.body);
        response.body
    }

    /// Sends a request with one `Host` header for each of `hosts`.
    fn send(&self, method: &str, path: &str, hosts: &[&str]) -> Response {
        let hosts: String = hosts.iter().map(|h| format!("Host: {h}\r\n")).collect();
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\n{hosts}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("a response has a head");
        Response {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            head: head.to_owned(),
            body: body.to_owned(),
        }
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (have, value) = line.split_once(": ")?;
            have.eq_ignore_ascii_case(name).then_some(value)
        })
    }
}

fn web(socket: &Path, port: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_loom"));
    command
        .arg("--socket")
        .arg(socket)
        .args(["web", "--port", port]);
    command
}

fn add_plan(client: &mut Client, slug: &str, title: &str, steps: Value) -> Value {
    client.ok(
        "plan.add",
        json!({"slug": slug, "title": title, "steps": steps}),
    )
}

/// Takes the started plan `slug`, whose steps are all closed, to archived.
fn archive(client: &mut Client, slug: &str) {
    client.ok("plan.complete", json!({"slug": slug}));
    client.ok("plan.archive", json!({"slug": slug, "body": "# Doc\n"}));
}

/// Fails unless `parts` all occur in `page`, in this order.
fn assert_in_order(page: &str, parts: &[&str]) {
    let mut rest = page;
    for part in parts {
        let at = rest
            .find(part)
            .unwrap_or_else(|| panic!("{part:?} is missing or out of order in {page}"));
        rest = &rest[at + part.len()..];
    }
}

#[test]
fn web_lists_active_completed_and_archived_plans_with_their_progress() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let steps = json!([{"title": "a"}, {"title": "b"}, {"title": "c"}, {"title": "d"}]);
    for (slug, title) in [("old", "The old one"), ("over", "The finished one")] {
        add_plan(&mut client, slug, title, json!([]));
        client.ok("plan.start", json!({"slug": slug}));
    }
    archive(&mut client, "old");
    client.ok("plan.complete", json!({"slug": "over"}));
    add_plan(&mut client, "idea", "The proposed one", json!([]));
    let tree = add_plan(&mut client, "now", "The <b>current</b> one", steps)["tree"].take();
    client.ok("plan.start", json!({"slug": "now"}));
    client.ok("task.set", json!({"id": tree[0]["id"], "status": "done"}));
    client.ok(
        "task.set",
        json!({"id": tree[1]["id"], "status": "dropped"}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page("/plans");

    assert_in_order(
        &page,
        &[
            "Active",
            "href=\"/plans/idea\"",
            "href=\"/plans/now\"",
            "The &#60;b&#62;current&#60;/b&#62; one",
            "1/3 done",
            "Completed",
            "href=\"/plans/over\"",
            "Archived",
            "href=\"/plans/old\"",
        ],
    );
}

#[test]
fn web_answers_only_requests_addressed_to_this_machine() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());
    let port = web.address.rsplit_once(':').unwrap().1;
    let with_port = format!("LocalHost:{port}");
    let cases: [(&[&str], bool); 12] = [
        (&[&web.address], true),
        (&["127.0.0.1"], true),
        (&["localhost"], true),
        (&[&with_port], true),
        (&[], false),
        (&["127.0.0.1", "127.0.0.1"], false),
        (&["localhost", "evil.example"], false),
        (&["evil.example"], false),
        (&["localhost.evil.example"], false),
        (&["evil.example:7717"], false),
        (&["localhost:evil"], false),
        (&["127.0.0.1@evil.example"], false),
    ];

    for (path, found) in [("/plans", 200), ("/static/style.css", 200), ("/nope", 404)] {
        for (hosts, allowed) in &cases {
            let status = web.send("GET", path, hosts).status;

            let expected = if *allowed { found } else { 403 };
            assert_eq!(status, expected, "{path} with Host {hosts:?}");
        }
    }
}

#[test]
fn web_has_no_route_that_takes_another_method() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());

    for method in ["POST", "PUT", "DELETE"] {
        for path in ["/", "/plans", "/static/style.css"] {
            let response = web.send(method, path, &["localhost"]);

            assert_eq!(response.status, 405, "{method} {path}");
        }
    }
}

#[test]
fn web_sends_its_security_headers_with_every_answer() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());
    let refused = web.send("GET", "/plans", &["evil.example"]);

    for response in [
        web.get("/plans"),
        web.get("/nope"),
        web.get("/static/style.css"),
        refused,
    ] {
        let csp = response.header("content-security-policy").unwrap();
        assert!(csp.contains("default-src 'none'"), "{csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        assert!(csp.contains("form-action 'self'"), "{csp}");
        assert!(!csp.contains("unsafe"), "{csp}");
        assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(response.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(response.header("cache-control"), Some("no-store"));
    }
    let css = web.get("/static/style.css");
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));
    assert!(css.body.contains("prefers-color-scheme: dark"));
}

#[test]
fn web_shows_an_unknown_address_in_the_layout() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());

    let response = web.get("/nope&more");

    assert_eq!(response.status, 404);
    assert!(
        response.body.contains("/nope&#38;more"),
        "{}",
        response.body
    );
    assert!(
        response.body.contains("href=\"/plans\""),
        "{}",
        response.body
    );
    // The place where the page says that it is not up to date.
    assert!(
        response.body.contains("role=\"status\""),
        "{}",
        response.body
    );
}

#[test]
fn web_names_a_taken_port_and_the_flag_that_changes_it() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let dir = tempfile::tempdir().unwrap();

    let out = web(&dir.path().join("none.sock"), &port).output().unwrap();

    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains(&port), "{stderr}");
    assert!(stderr.contains("--port"), "{stderr}");
}

#[test]
fn web_says_that_loomd_is_away_and_loads_once_it_is_back() {
    let mut daemon = Daemon::start();
    add_plan(&mut daemon.client(), "now", "The current one", json!([]));
    daemon.kill();
    let web = Web::start(daemon.socket());

    let away = web.get("/plans");
    daemon.start_again();
    let back = web.page("/plans");

    assert_eq!(away.status, 503);
    let socket = daemon.socket().to_str().unwrap();
    assert!(away.body.contains(socket), "{}", away.body);
    assert!(away.body.contains("href=\"/plans\""), "{}", away.body);
    assert!(back.contains("The current one"), "{back}");
}

const HOSTILE: &str = "Text **bold**\n\n<script>alert(1)</script>\n\n\
                       [bad](JavaScript:alert(1)) [good](https://example.com/good)\n";

/// Fails unless `page` shows [`HOSTILE`] as rendered Markdown that can do nothing.
fn assert_hostile_text_is_harmless(page: &str) {
    assert!(page.contains("<strong>bold</strong>"), "{page}");
    assert!(page.contains("&lt;script&gt;alert(1)"), "{page}");
    assert!(!page.contains("<script>"), "{page}");
    assert!(!page.to_lowercase().contains("javascript:"), "{page}");
    assert!(
        page.contains("<a href=\"https://example.com/good\">good</a>"),
        "{page}"
    );
}

#[test]
fn web_shows_a_plan_with_its_goal_progress_steps_and_replies() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = client.ok(
        "plan.add",
        json!({"slug": "now", "title": "The <b>current</b> one", "body": HOSTILE,
               "goal": "Totals include tax", "repos": ["acme/shop"],
               "steps": [{"title": "Contract"}, {"title": "Files & formats"}]}),
    );
    let [one, two] = [0, 1].map(|i| plan["tree"][i]["id"].as_str().unwrap().to_owned());
    client.ok("plan.start", json!({"slug": "now"}));
    client.ok(
        "plan.expand",
        json!({"slug": "now", "parent": two, "steps": [{"title": "Nested step"}]}),
    );
    client.ok("task.set", json!({"id": one, "status": "done"}));
    client.ok("task.claim", json!({"id": two, "by": "me@/src/shop"}));
    client.ok(
        "plan.reply",
        json!({"slug": "now", "author": "claude", "body": "Decided *this*."}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page("/plans/now");

    assert_hostile_text_is_harmless(&page);
    assert_in_order(
        &page,
        &[
            "<title>The &#60;b&#62;current",
            "in progress",
            "1/3 done",
            "acme/shop",
            "Totals include tax",
            "claude",
            "Decided <em>this</em>.",
        ],
    );
    assert_eq!(cards(&page, "now", "done"), ["Contract"]);
    assert_eq!(cards(&page, "now", "doing"), ["Files &#38; formats"]);
    assert_eq!(cards(&page, "now", "ready"), ["Nested step"]);
    let card = card_tag(&page, &one);
    assert!(
        card.contains(&format!("href=\"/plans/now?task={one}\"")),
        "{card}"
    );
}

#[test]
fn web_shows_an_archived_plan_and_its_doc() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "old",
        "The old one",
        json!([{"title": "Only"}]),
    );
    client.ok("plan.start", json!({"slug": "old"}));
    client.ok(
        "task.set",
        json!({"id": plan["tree"][0]["id"], "status": "done"}),
    );
    archive(&mut client, "old");
    let web = Web::start(daemon.socket());

    let page = web.page("/plans/old");

    let doc = daemon.vault().join("docs/old.md");
    assert_in_order(&page, &["The old one", "archived", "1/1 done"]);
    assert_eq!(cards(&page, "old", "done"), ["Only"]);
    assert!(page.contains(doc.to_str().unwrap()), "{page}");
}

#[test]
fn web_names_a_plan_that_does_not_exist() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());

    for (path, name) in [
        ("/plans/none", "none"),
        ("/plans/%3Cb%3E%20x", "&#60;b&#62; x"),
    ] {
        let response = web.get(path);

        assert_eq!(response.status, 404, "{path}");
        assert!(response.body.contains(name), "{}", response.body);
        assert!(
            response.body.contains("href=\"/plans\""),
            "{}",
            response.body
        );
    }
}

/// Adds a task and returns its id.
fn add_task(client: &mut Client, params: Value) -> String {
    client.ok("task.add", params)["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn web_shows_a_task_with_its_body_research_and_replies() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "now", "The current one", json!([]));
    let id = add_task(
        &mut client,
        json!({"title": "Fix <i>tax</i>", "body": HOSTILE, "plan": "now", "repo": "acme/shop",
               "tags": ["cart"], "priority": "high", "url": "https://example.com/412"}),
    );
    client.ok(
        "task.research",
        json!({"id": id, "author": "scout", "heading": "Where", "body": "In `Cart#total`."}),
    );
    client.ok(
        "task.reply",
        json!({"id": id, "author": "claude", "body": "Staged ~~two~~ one."}),
    );
    client.ok(
        "task.request",
        json!({"id": id, "by": "anton", "body": "Look **here**"}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/tasks/{id}"));

    assert_hostile_text_is_harmless(&page);
    assert_in_order(
        &page,
        &[
            "Fix &#60;i&#62;tax&#60;/i&#62;",
            "waiting",
            "href=\"/plans/now\"",
            "acme/shop",
            "href=\"https://example.com/412\"",
            "Look <strong>here</strong>",
            "<strong>bold</strong>",
            "Research",
            "<h4>Where</h4>",
            "<code>Cart#total</code>",
            "Staged <del>two</del> one.",
        ],
    );
}

#[test]
fn web_does_not_link_a_task_to_an_address_that_could_run() {
    let daemon = Daemon::start();
    let id = add_task(
        &mut daemon.client(),
        json!({"title": "Bad", "url": "JavaScript:alert(1)"}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/tasks/{id}"));

    assert!(page.contains("JavaScript:alert(1)"), "{page}");
    assert!(!page.contains("href=\"JavaScript"), "{page}");
}

#[test]
fn web_shows_blockers_wherever_they_are_and_what_a_task_blocks() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let old = add_plan(
        &mut client,
        "old",
        "Old",
        json!([{"title": "Archived one"}]),
    );
    let archived = old["tree"][0]["id"].clone();
    client.ok("plan.start", json!({"slug": "old"}));
    client.ok("task.set", json!({"id": archived, "status": "done"}));
    archive(&mut client, "old");
    let other = add_plan(
        &mut client,
        "other",
        "Other",
        json!([{"title": "Elsewhere"}]),
    );
    let elsewhere = other["tree"][0]["id"].clone();
    let finished = add_task(&mut client, json!({"title": "Finished one"}));
    client.ok("task.set", json!({"id": finished, "status": "done"}));
    let gone = add_task(&mut client, json!({"title": "Gone one"}));
    let blockers = json!([archived, elsewhere, finished, gone]);
    let id = add_task(
        &mut client,
        json!({"title": "Middle", "blocked_by": blockers}),
    );
    let later = add_task(&mut client, json!({"title": "Later", "blocked_by": [id]}));
    client.ok("task.set", json!({"id": later, "status": "dropped"}));
    add_task(&mut client, json!({"title": "Unrelated"}));
    client.ok("subscribe", json!({}));
    std::fs::remove_file(daemon.vault().join(format!("tasks/{gone}.md"))).unwrap();
    while client.event()["params"]["deleted"] != true {}
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/tasks/{id}"));

    assert_in_order(
        &page,
        &[
            "Blocked by",
            "Archived one",
            "Elsewhere",
            "href=\"/plans/other\"",
            "done",
            "Finished one",
            &gone,
            "no longer exists",
            "Blocks",
            "dropped",
            "Later",
        ],
    );
    assert!(!page.contains("Unrelated"), "{page}");
    assert!(!page.contains(&format!("href=\"/tasks/{gone}\"")), "{page}");
}

#[test]
fn web_shows_an_archived_task_and_what_it_blocks() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "old",
        "Old",
        json!([{"title": "Archived one"}]),
    );
    let id = plan["tree"][0]["id"].as_str().unwrap().to_owned();
    client.ok(
        "task.research",
        json!({"id": id, "author": "scout", "body": "Kept findings."}),
    );
    add_task(&mut client, json!({"title": "Later", "blocked_by": [id]}));
    client.ok("plan.start", json!({"slug": "old"}));
    client.ok("task.set", json!({"id": id, "status": "done"}));
    archive(&mut client, "old");
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/tasks/{id}"));

    assert_in_order(
        &page,
        &[
            "Archived one",
            "archived",
            "Blocks",
            "Later",
            "Kept findings.",
        ],
    );
}

#[test]
fn web_names_a_task_that_does_not_exist() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());

    let response = web.get("/tasks/01NOPE");

    assert_eq!(response.status, 404);
    assert!(response.body.contains("01NOPE"), "{}", response.body);
    assert!(
        response.body.contains("href=\"/plans\""),
        "{}",
        response.body
    );
}

#[test]
fn web_loads_a_page_after_loomd_restarts_between_two_loads() {
    let mut daemon = Daemon::start();
    add_plan(&mut daemon.client(), "now", "The current one", json!([]));
    let web = Web::start(daemon.socket());

    let before = web.page("/plans/now");
    daemon.kill();
    daemon.start_again();
    let after = web.page("/plans/now");

    assert!(before.contains("The current one"), "{before}");
    assert!(after.contains("The current one"), "{after}");
}

/// The connections that pages of `loom web` make to `loomd`, each with its first request. The one
/// that asks for events comes at any time, so it gets its answer here and then hears nothing.
fn page_connections(loomd: UnixListener) -> Receiver<(UnixStream, Value)> {
    let (sender, connections) = channel();
    std::thread::spawn(move || {
        let mut subscribers = Vec::new();
        for stream in loomd.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&stream);
            if request["method"] == "subscribe" {
                answer(&mut stream, &request, "result", Value::Null);
                subscribers.push(stream);
            } else if sender.send((stream, request)).is_err() {
                return;
            }
        }
    });
    connections
}

fn read_request(stream: &UnixStream) -> Value {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn answer(stream: &mut UnixStream, request: &Value, field: &str, value: Value) {
    let mut response = json!({"jsonrpc": "2.0", "id": request["id"]});
    response[field] = value;
    writeln!(stream, "{response}").unwrap();
}

#[test]
fn web_tries_a_call_once_more_when_its_connection_dies() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let pages = page_connections(loomd);
    let web = Web::start(&socket);
    let dying = std::thread::spawn(move || {
        drop(pages.recv().unwrap());
        let (mut stream, request) = pages.recv().unwrap();
        answer(&mut stream, &request, "result", json!([]));
        read_request(&stream);
        drop(stream);
        drop(pages.recv().unwrap());
    });

    let retried = web.get("/plans");
    let given_up = web.get("/plans");

    assert_eq!(retried.status, 200, "{}", retried.body);
    assert_eq!(given_up.status, 503, "{}", given_up.body);
    dying.join().unwrap();
}

#[test]
fn web_gives_up_on_a_loomd_that_never_answers_and_then_connects_anew() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let pages = page_connections(loomd);
    let web = Web::start(&socket);
    let silent = std::thread::spawn(move || {
        let (mut stuck, _) = pages.recv().unwrap();
        // Blocks until loom web closes the connection.
        assert_eq!(stuck.read(&mut [0]).unwrap(), 0);
        let (mut stream, request) = pages.recv().unwrap();
        answer(&mut stream, &request, "result", json!([]));
    });

    let started = Instant::now();
    let slow = web.get("/plans");
    let waited = started.elapsed().as_secs();
    let next = web.get("/plans");

    assert_eq!(slow.status, 503, "{}", slow.body);
    assert!((4..10).contains(&waited), "gave up after {waited} seconds");
    assert!(slow.body.contains("5 seconds"), "{}", slow.body);
    assert!(
        slow.body.contains(socket.to_str().unwrap()),
        "{}",
        slow.body
    );
    assert_eq!(next.status, 200, "{}", next.body);
    silent.join().unwrap();
}

#[test]
fn web_passes_on_any_other_error_from_loomd() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let pages = page_connections(loomd);
    let web = Web::start(&socket);
    let failing = std::thread::spawn(move || {
        let (mut stream, request) = pages.recv().unwrap();
        let error = json!({"code": -32004, "message": "cannot parse <now>.md"});
        answer(&mut stream, &request, "error", error);
    });

    let response = web.get("/plans");

    assert_eq!(response.status, 502);
    let body = response.body;
    assert!(body.contains("cannot parse &#60;now&#62;.md"), "{body}");
    assert!(body.contains("href=\"/plans\""), "{body}");
    failing.join().unwrap();
}

#[test]
fn web_shows_the_same_state_for_a_task_as_the_board() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add_task(&mut client, json!({"title": "First"}));
    let claimed = add_task(
        &mut client,
        json!({"title": "Second", "blocked_by": [blocker]}),
    );
    let by = "claude-01JD@/src/shop-tax";
    client.ok(
        "task.claim",
        json!({"id": claimed, "by": by, "force": true}),
    );
    let web = Web::start(daemon.socket());

    let first = web.page(&format!("/tasks/{blocker}"));
    let second = web.page(&format!("/tasks/{claimed}"));

    assert_in_order(
        &first,
        &[">ready</span>", "Blocks", ">doing</span>", "Second"],
    );
    assert_in_order(
        &second,
        &[
            ">doing</span>",
            ">blocked</span>",
            &format!("title=\"{by}\">claimed by shop-tax</span>"),
            &format!("<dd>{by}</dd>"),
            "Blocked by",
            ">ready</span>",
        ],
    );
}

/// A loomd that answers `method` after `delay`, and nothing else ever.
fn answers_only(loomd: UnixListener, method: &'static str, delay: Duration, result: Value) {
    for stream in loomd.incoming() {
        let mut stream = stream.unwrap();
        let result = result.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
                if request["method"] == method {
                    std::thread::sleep(delay);
                    answer(&mut stream, &request, "result", result.clone());
                }
            }
        });
    }
}

#[test]
fn web_gives_a_page_five_seconds_however_many_calls_it_makes() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let task = json!({"id": "1", "title": "One", "status": "open", "created": "", "tags": [],
                      "priority": "normal", "blocked": false, "blocked_by": [],
                      "archived": false, "body": "", "replies": []});
    std::thread::spawn(move || answers_only(loomd, "task.get", Duration::from_secs(3), task));
    let web = Web::start(&socket);

    let started = Instant::now();
    let response = web.get("/tasks/1");
    let waited = started.elapsed().as_secs();

    assert_eq!(response.status, 503, "{}", response.body);
    assert!((4..8).contains(&waited), "gave up after {waited} seconds");
}

/// The titles of the cards in one cell of a board, folded ones included. `plan` is a slug, or
/// empty for the row of tasks in no plan.
fn cards(page: &str, plan: &str, state: &str) -> Vec<String> {
    titles(cell(page, plan, state))
}

/// The titles of all cards in `html`, but for those too long to be shown whole.
fn titles(html: &str) -> Vec<String> {
    let titles = html.split("<span class=\"title\">").skip(1);
    titles
        .map(|rest| rest.split("</span>").next().unwrap().to_owned())
        .collect()
}

fn cell<'a>(page: &'a str, plan: &str, state: &str) -> &'a str {
    let row = between(page, &format!("data-plan=\"{plan}\""), "</section>");
    let cell = format!("<div class=\"cell\" data-state=\"{state}\">");
    let (_, rest) = row
        .split_once(&cell)
        .unwrap_or_else(|| panic!("no {state} cell in {row}"));
    rest.split("<div class=\"cell\"").next().unwrap()
}

/// What is in `text` after `start` and before the next `end`.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = text
        .split_once(start)
        .unwrap_or_else(|| panic!("no {start} in {text}"));
    rest.split_once(end).unwrap().0
}

/// The opening tag of the card of task `id`.
fn card_tag<'a>(page: &'a str, id: &str) -> &'a str {
    between(page, &format!("id=\"card-{id}\""), ">")
}

/// Adds a plan with a step for each title, and returns their ids.
fn add_steps<const N: usize>(client: &mut Client, slug: &str, titles: [&str; N]) -> [String; N] {
    let steps = titles.map(|title| json!({"title": title}));
    let plan = add_plan(client, slug, slug, json!(steps.to_vec()));
    std::array::from_fn(|i| plan["tree"][i]["id"].as_str().unwrap().to_owned())
}

const COLUMNS: [&str; 4] = ["waiting", "ready", "doing", "done"];

#[test]
fn board_puts_each_task_in_the_column_of_its_state() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_steps(&mut client, "idea", ["Not started"]);
    let [elsewhere, other_done] = add_steps(&mut client, "other", ["Elsewhere", "Over there"]);
    let [free, held, after, claimed, done, dropped] = add_steps(
        &mut client,
        "now",
        ["Free", "Held", "After", "Claimed", "Finished", "Given up"],
    );
    for slug in ["other", "now"] {
        client.ok("plan.start", json!({"slug": slug}));
    }
    for id in [&done, &other_done] {
        client.ok("task.set", json!({"id": id, "status": "done"}));
    }
    client.ok("task.set", json!({"id": dropped, "status": "dropped"}));
    client.ok(
        "task.set",
        json!({"id": held, "blocked_by": [elsewhere, free]}),
    );
    client.ok(
        "task.set",
        json!({"id": after, "blocked_by": [other_done, dropped]}),
    );
    client.ok(
        "task.set",
        json!({"id": claimed, "blocked_by": [elsewhere]}),
    );
    client.ok(
        "task.claim",
        json!({"id": claimed, "by": "claude-1@/src/shop-tax/", "force": true}),
    );
    add_task(&mut client, json!({"title": "Loose"}));
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    let row = |plan| COLUMNS.map(|state| cards(&page, plan, state).join(", "));
    assert_eq!(row("idea"), ["Not started", "", "", ""]);
    assert_eq!(row("other"), ["", "Elsewhere", "", "Over there"]);
    assert_eq!(row("now"), ["Held", "Free, After", "Claimed", "Finished"]);
    assert_eq!(row(""), ["", "Loose", "", ""]);
    assert!(!page.contains("Given up"), "{page}");
    assert!(cell(&page, "now", "waiting").contains("blocked by 2"));
    let doing = cell(&page, "now", "doing");
    assert!(doing.contains("blocked by 1"), "{doing}");
    assert!(
        doing.contains("title=\"claude-1@/src/shop-tax/\">shop-tax<"),
        "{doing}"
    );
    assert!(!cell(&page, "now", "ready").contains(">blocked"));
}

#[test]
fn board_cards_name_the_tasks_that_pointing_at_them_marks() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [far, first] = add_steps(&mut client, "other", ["Far", "First"]);
    let [middle, last, end] = add_steps(&mut client, "now", ["Middle", "Last", "End"]);
    for (id, blocked_by) in [
        (&first, json!([far])),
        (&middle, json!([first])),
        (&last, json!([middle])),
        (&end, json!([last, middle])),
    ] {
        client.ok("task.set", json!({"id": id, "blocked_by": blocked_by}));
    }
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    let card = card_tag(&page, &middle);
    assert!(
        card.contains(&format!("data-blocked-by=\"{first}\"")),
        "{card}"
    );
    assert!(
        card.contains(&format!("data-blocks=\"{last} {end}\"")),
        "{card}"
    );
    let card = card_tag(&page, &far);
    assert!(card.contains("data-blocked-by=\"\""), "{card}");
    assert!(card.contains(&format!("data-blocks=\"{first}\"")), "{card}");
}

#[test]
fn board_rows_with_work_left_come_first_and_the_urgent_cards_in_them() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [only] = add_steps(&mut client, "finished", ["Only"]);
    let [plain, low, high, urgent, _] = add_steps(
        &mut client,
        "now",
        ["Plain", "Low", "High", "Urgent", "Second"],
    );
    add_steps(&mut client, "empty", []);
    for slug in ["finished", "now"] {
        client.ok("plan.start", json!({"slug": slug}));
    }
    client.ok("task.set", json!({"id": only, "status": "done"}));
    for (id, priority) in [(&low, "low"), (&high, "high"), (&urgent, "urgent")] {
        client.ok("task.set", json!({"id": id, "priority": priority}));
    }
    client.ok(
        "plan.expand",
        json!({"slug": "now", "parent": plain, "steps": [{"title": "Nested"}]}),
    );
    add_task(&mut client, json!({"title": "Loose"}));
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    assert_in_order(
        &page,
        &[
            "data-plan=\"now\"",
            "data-plan=\"finished\"",
            "data-plan=\"\"",
        ],
    );
    assert_in_order(
        &page,
        &[
            "data-plan=\"empty\"",
            "No steps yet",
            "data-plan=\"finished\"",
        ],
    );
    let ready = cards(&page, "now", "ready");
    assert_eq!(
        ready,
        ["Urgent", "High", "Plain", "Second", "Nested", "Low"]
    );
    let ready = cell(&page, "now", "ready");
    assert_in_order(
        ready,
        &["Urgent", ">urgent<", "High", ">high<", "Low", ">low<"],
    );
    assert!(!ready.contains(">normal<"), "{ready}");
    assert_in_order(ready, &["class=\"parent\">Plain<", "Nested"]);
}

#[test]
fn board_folds_all_but_the_four_latest_finished_steps() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let ids = add_steps(&mut client, "now", ["1", "2", "3", "4", "5", "6"]);
    client.ok("plan.start", json!({"slug": "now"}));
    for id in &ids {
        client.ok("task.set", json!({"id": id, "status": "done"}));
    }
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    assert_eq!(cards(&page, "now", "done"), ["6", "5", "4", "3", "2", "1"]);
    let done = cell(&page, "now", "done");
    assert_in_order(
        done,
        &[">3<", "<details", "2 more", ">2<", ">1<", "</details>"],
    );
}

#[test]
fn board_shows_finished_tasks_in_no_plan_only_when_asked() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    for (title, repo) in [("Old one", "acme/shop"), ("Older one", "acme/reports")] {
        let id = add_task(&mut client, json!({"title": title, "repo": repo}));
        client.ok("task.set", json!({"id": id, "status": "done"}));
    }
    add_task(&mut client, json!({"title": "Loose"}));
    let web = Web::start(daemon.socket());

    let hidden = web.page("/");
    let shown = web.page("/?finished=1");
    let of_repo = web.page("/?repo=acme/shop");

    assert!(!hidden.contains("Old one"), "{hidden}");
    assert!(hidden.contains("2 finished tasks in no plan"), "{hidden}");
    assert_eq!(cards(&shown, "", "done"), ["Older one", "Old one"]);
    assert_eq!(cards(&shown, "", "ready"), ["Loose"]);
    assert!(of_repo.contains("1 finished task in no plan"), "{of_repo}");
}

#[test]
fn board_filters_by_repo_and_plan() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    for (slug, repo) in [("a", "acme/shop"), ("b", "acme/reports")] {
        client.ok(
            "plan.add",
            json!({"slug": slug, "title": slug, "steps": [
                {"title": format!("{slug} here"), "repo": repo},
                {"title": format!("{slug} odd"), "repo": "a&b/<c> d+é"}]}),
        );
    }
    add_task(&mut client, json!({"title": "Loose", "repo": "Acme/Shop"}));
    add_task(
        &mut client,
        json!({"title": "Other", "repo": "acme/reports"}),
    );
    let web = Web::start(daemon.socket());
    let shown = |address: &str| titles(&web.page(address));

    assert_eq!(
        shown("/?repo=&plan="),
        ["a here", "a odd", "b here", "b odd", "Loose", "Other"]
    );
    assert_eq!(shown("/?repo=acme%2Fshop"), ["a here", "Loose"]);
    assert_eq!(shown("/?plan=b"), ["b here", "b odd"]);
    assert_eq!(shown("/?repo=acme/reports&plan=b"), ["b here"]);
    let odd = "/?repo=a%26b%2F%3Cc%3E+d%2B%C3%A9&plan=a";
    assert_eq!(shown(odd), ["a odd"]);
    let page = web.page(odd);
    assert!(
        page.contains("<option value=\"a&#38;b/&#60;c&#62; d+é\" selected>"),
        "{page}"
    );
}

#[test]
fn board_says_when_it_is_empty_and_when_a_filter_matches_nothing() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());

    let empty = web.page("/");
    add_steps(&mut daemon.client(), "now", ["Step"]);
    let unmatched = ["/?repo=none", "/?plan=none", "/?repo=none&plan=now"].map(|a| web.page(a));

    assert!(empty.contains("nothing on the board"), "{empty}");
    for page in unmatched {
        assert!(page.contains("No task matches"), "{page}");
        assert!(page.contains("<a href=\"/\" hx-boost=\"true\">"), "{page}");
    }
}

#[test]
fn board_keeps_a_task_whose_plan_is_gone() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_steps(&mut client, "gone", ["Orphan"]);
    client.ok("subscribe", json!({}));
    std::fs::remove_file(daemon.vault().join("plans/gone.md")).unwrap();
    while client.event()["params"]["deleted"] != true {}
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    assert_eq!(cards(&page, "", "ready"), ["Orphan"]);
}

#[test]
fn board_escapes_what_a_card_shows() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let bad = "<script>x</script>\" onclick=\"x";
    client.ok(
        "plan.add",
        json!({"slug": "now", "title": bad, "steps": [{"title": bad, "repo": bad}]}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    assert!(!page.contains("<script>"), "{page}");
    assert!(!page.contains("\" onclick"), "{page}");
    assert!(page.matches("&#60;script&#62;x").count() >= 3, "{page}");
}

/// The task panel of a page.
fn panel(page: &str) -> &str {
    between(page, "<aside id=\"panel\"", "</aside>")
}

#[test]
fn board_opens_a_task_in_a_panel_whose_links_keep_the_filters() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add_task(&mut client, json!({"title": "First", "repo": "a&b/c"}));
    let id = add_task(
        &mut client,
        json!({"title": "Second", "repo": "a&b/c", "body": HOSTILE, "blocked_by": [blocker]}),
    );
    let web = Web::start(daemon.socket());

    let closed = web.page("/?repo=a%26b%2Fc&finished=1");
    let open = web.page(&format!("/?repo=a%26b%2Fc&finished=1&task={id}"));

    let address = |id: &str| format!("href=\"/?repo=a%26b%2Fc&#38;finished=1&#38;task={id}\"");
    assert!(!closed.contains("id=\"panel\""), "{closed}");
    assert!(card_tag(&closed, &id).contains(&address(&id)), "{closed}");
    let panel = panel(&open);
    assert_hostile_text_is_harmless(panel);
    assert_in_order(
        panel,
        &[
            &format!("href=\"/tasks/{id}\""),
            "href=\"/?repo=a%26b%2Fc&#38;finished=1\"",
            "Second",
            "Blocked by",
            &address(&blocker),
            "First",
        ],
    );
    assert_eq!(cards(&open, "", "waiting"), ["Second"]);
    assert!(card_tag(&open, &id).contains("aria-current"), "{open}");
    assert!(
        open.contains(&format!("name=\"task\" value=\"{id}\"")),
        "{open}"
    );
}

#[test]
fn board_opens_a_task_that_is_not_on_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [step] = add_steps(&mut client, "old", ["Archived step"]);
    client.ok("plan.start", json!({"slug": "old"}));
    client.ok("task.set", json!({"id": step, "status": "done"}));
    archive(&mut client, "old");
    add_task(&mut client, json!({"title": "Loose"}));
    let web = Web::start(daemon.socket());

    let archived = web.page(&format!("/?task={step}"));
    let unknown = web.page("/?task=%3Cb%3Enope");

    assert!(panel(&archived).contains("Archived step"), "{archived}");
    assert!(panel(&unknown).contains("&#60;b&#62;nope"), "{unknown}");
    assert!(panel(&unknown).contains("href=\"/\""), "{unknown}");
    for page in [archived, unknown] {
        assert_eq!(cards(&page, "", "ready"), ["Loose"]);
    }
}

#[test]
fn board_answers_an_htmx_request_with_the_whole_page() {
    let daemon = Daemon::start();
    let id = add_task(&mut daemon.client(), json!({"title": "Loose"}));
    let web = Web::start(daemon.socket());
    // Both pages then have the same version.
    let (_heard, _) = web.follow();
    let path = format!("/?task={id}");
    let host = format!("{}\r\nHX-Request: true\r\nHX-Boosted: true", web.address);

    let swapped = web.send("GET", &path, &[&host]);

    assert_eq!(swapped.body, web.page(&path));
}

#[test]
fn board_links_keep_the_plan_filter() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [first, second] = add_steps(&mut client, "now", ["First", "Second"]);
    client.ok("task.set", json!({"id": second, "blocked_by": [first]}));
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/?plan=now&task={second}"));

    let to_first = format!("href=\"/?plan=now&#38;task={first}\"");
    assert!(card_tag(&page, &first).contains(&to_first), "{page}");
    assert_in_order(panel(&page), &["href=\"/?plan=now\"", &to_first]);
}

#[test]
fn board_says_when_every_step_of_a_plan_is_dropped() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [dropped] = add_steps(&mut client, "now", ["Given up"]);
    client.ok("task.set", json!({"id": dropped, "status": "dropped"}));
    let web = Web::start(daemon.socket());

    let pages = ["/", "/plans/now"].map(|address| web.page(address));

    for page in pages {
        assert!(page.contains("Every step is dropped."), "{page}");
        assert!(page.contains("1 dropped"), "{page}");
        assert!(!page.to_lowercase().contains("no steps"), "{page}");
    }
}

#[test]
fn board_counts_a_blocker_named_twice_once() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add_task(&mut client, json!({"title": "First"}));
    let id = add_task(
        &mut client,
        json!({"title": "Second", "blocked_by": [blocker, blocker]}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/?task={id}"));

    assert!(
        cell(&page, "", "waiting").contains("blocked by 1"),
        "{page}"
    );
    let first = card_tag(&page, &blocker);
    assert!(first.contains(&format!("data-blocks=\"{id}\"")), "{first}");
    assert_eq!(panel(&page).matches(">First</a>").count(), 1, "{page}");
}

#[test]
fn board_counts_and_links_a_blocker_reopened_in_a_completed_plan() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [reopened] = add_steps(&mut client, "over", ["Reopened"]);
    client.ok("plan.start", json!({"slug": "over"}));
    client.ok("task.set", json!({"id": reopened, "status": "done"}));
    client.ok("plan.complete", json!({"slug": "over"}));
    client.ok("task.set", json!({"id": reopened, "status": "open"}));
    let id = add_task(
        &mut client,
        json!({"title": "Held", "blocked_by": [reopened]}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/?task={id}"));

    assert_eq!(titles(&page), ["Held"]);
    assert!(
        cell(&page, "", "waiting").contains("blocked by 1"),
        "{page}"
    );
    let link = format!("href=\"/?task={reopened}\"");
    assert_in_order(panel(&page), &["Blocked by", &link, "Reopened"]);
}

#[test]
fn board_of_one_plan_is_on_its_page() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [far] = add_steps(&mut client, "other", ["Far"]);
    let [first, dropped] = add_steps(&mut client, "idea", ["First", "Given up"]);
    add_steps(&mut client, "empty", []);
    client.ok("task.set", json!({"id": first, "blocked_by": [far]}));
    client.ok("task.set", json!({"id": dropped, "status": "dropped"}));
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/plans/idea?task={far}&repo=ignored"));
    let empty = web.page("/plans/empty");

    assert_eq!(cards(&page, "idea", "waiting"), ["First"]);
    assert!(cell(&page, "idea", "waiting").contains("blocked by 1"));
    assert_in_order(
        &page,
        &["data-plan=\"idea\"", "Dropped", "Given up", "Replies"],
    );
    let panel = panel(&page);
    assert_in_order(
        panel,
        &[
            "href=\"/plans/idea\"",
            "Far",
            "Blocks",
            &format!("href=\"/plans/idea?task={first}\""),
        ],
    );
    assert!(!page.contains("data-plan=\"other\""), "{page}");
    assert!(empty.contains("No steps yet"), "{empty}");
}

#[test]
fn board_leaves_out_ended_plans_and_the_blockers_that_ended_with_them() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [archived] = add_steps(&mut client, "old", ["Archived"]);
    let [completed] = add_steps(&mut client, "over", ["Completed"]);
    for (slug, id) in [("old", &archived), ("over", &completed)] {
        client.ok("plan.start", json!({"slug": slug}));
        client.ok("task.set", json!({"id": id, "status": "done"}));
    }
    let gone = add_task(&mut client, json!({"title": "Gone"}));
    add_task(
        &mut client,
        json!({"title": "After both", "blocked_by": [archived, completed]}),
    );
    add_task(
        &mut client,
        json!({"title": "After it", "blocked_by": [gone]}),
    );
    client.ok("plan.complete", json!({"slug": "over"}));
    archive(&mut client, "old");
    client.ok("subscribe", json!({}));
    std::fs::remove_file(daemon.vault().join(format!("tasks/{gone}.md"))).unwrap();
    while client.event()["params"]["deleted"] != true {}
    let web = Web::start(daemon.socket());

    let page = web.page("/");

    assert_eq!(page.matches("<section class=\"row\"").count(), 1, "{page}");
    assert_eq!(cards(&page, "", "ready"), ["After both", "After it"]);
}

#[test]
fn board_serves_its_scripts_from_files_and_runs_no_others() {
    let daemon = Daemon::start();
    let id = add_task(&mut daemon.client(), json!({"title": "Loose"}));
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/?task={id}"));
    let scripts = [
        "/static/htmx.js",
        "/static/board.js",
        "/static/live.js",
        "/static/news.js",
    ]
    .map(|path| web.get(path));

    let tags: Vec<&str> = page
        .split("<script")
        .skip(1)
        .map(|rest| rest.split("</script>").next().unwrap())
        .collect();
    assert_eq!(
        tags,
        [
            " src=\"/static/htmx.js\" defer>",
            " src=\"/static/board.js\" defer>",
            " src=\"/static/live.js\" type=\"module\">"
        ]
    );
    for script in scripts {
        assert_eq!(script.status, 200);
        assert_eq!(
            script.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
    }
}

#[test]
fn board_links_change_the_page_in_place_and_other_links_do_not() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [first, second] = add_steps(&mut client, "now", ["First", "Second"]);
    client.ok("task.set", json!({"id": second, "blocked_by": [first]}));
    let web = Web::start(daemon.socket());

    let board = web.page(&format!("/?task={second}"));
    let plan = web.page(&format!("/plans/now?task={second}"));
    let task = web.page(&format!("/tasks/{second}"));

    for page in [&board, &plan] {
        assert!(
            card_tag(page, &first).contains("hx-boost=\"true\""),
            "{page}"
        );
        let panel = panel(page);
        assert_eq!(panel.matches("hx-boost=\"true\"").count(), 2, "{panel}");
        assert!(
            panel.contains(&format!("<a href=\"/tasks/{second}\">")),
            "{panel}"
        );
    }
    assert!(!task.contains("hx-boost"), "{task}");
}

#[test]
fn web_marks_the_page_you_are_on_in_the_navigation() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [step] = add_steps(&mut client, "now", ["Step"]);
    let web = Web::start(daemon.socket());
    let marked = |address: &str| {
        let page = web.page(address);
        let nav = between(&page, "<nav id=\"views\">", "</nav>").to_owned();
        let links = nav
            .split("<a ")
            .filter(|link| link.contains("aria-current"));
        links
            .map(|link| between(link, ">", "</a>").to_owned())
            .collect::<Vec<_>>()
    };

    assert_eq!(marked("/?repo=none"), ["Board"]);
    assert_eq!(marked("/graph?repo=none"), ["Graph"]);
    assert_eq!(marked("/plans"), ["Plans"]);
    assert_eq!(marked("/plans/now"), ["Plans"]);
    assert_eq!(marked("/plans/now/graph"), ["Plans"]);
    assert_eq!(marked("/notes?repo=none"), ["Notes"]);
    assert!(web.page("/plans").contains("<a href=\"/notes\">Notes</a>"));
    assert!(marked(&format!("/tasks/{step}")).is_empty());
}

/// The band of plan `slug` in a graph, or of the tasks in no plan when it is empty.
fn band<'a>(page: &'a str, slug: &str) -> &'a str {
    let band = format!("<g class=\"band\" data-plan=\"{slug}\">");
    between(page, &band, "</g>")
}

/// The slugs of the plans that have a band, from the top.
fn bands(page: &str) -> Vec<&str> {
    let bands = page.split("<g class=\"band\" data-plan=\"").skip(1);
    bands.map(|rest| rest.split_once('"').unwrap().0).collect()
}

/// The classes of the arrow between two tasks, if there is one.
fn arrow<'a>(page: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let ends = format!("data-from=\"{from}\" data-to=\"{to}\">");
    let (before, _) = page.split_once(&ends)?;
    let (_, classes) = before.trim_end().strip_suffix('"')?.rsplit_once('"')?;
    Some(classes)
}

fn is_outside(page: &str, id: &str) -> bool {
    page.contains(&format!("outside\" id=\"card-{id}\""))
}

fn block<const N: usize>(client: &mut Client, id: &str, blockers: [&str; N]) {
    client.ok(
        "task.set",
        json!({"id": id, "blocked_by": blockers.to_vec()}),
    );
}

#[test]
fn graph_shows_every_step_with_its_state_and_an_arrow_from_each_blocker() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [far] = add_steps(&mut client, "idea", ["Far"]);
    let [first, second, held, _, dropped] = add_steps(
        &mut client,
        "now",
        ["First", "Second", "Held", "Loose", "Given up"],
    );
    client.ok("plan.start", json!({"slug": "now"}));
    block(&mut client, &second, [&first]);
    block(&mut client, &held, [&first, &second, &far, &dropped]);
    client.ok("task.set", json!({"id": first, "status": "done"}));
    client.ok("task.set", json!({"id": dropped, "status": "dropped"}));
    client.ok(
        "task.claim",
        json!({"id": held, "by": "claude-1@/src/shop-tax", "force": true}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page("/graph");

    assert_eq!(bands(&page), ["idea", "now"]);
    assert_eq!(titles(band(&page, "idea")), ["Far"]);
    let now = band(&page, "now");
    assert_eq!(titles(now), ["First", "Second", "Held", "Loose"]);
    assert_in_order(
        now,
        &[
            "href=\"/plans/now\"",
            "1/4 done, 1 dropped",
            "First",
            "No dependencies",
            "Loose",
        ],
    );
    for (id, state) in [
        (&far, "waiting"),
        (&first, "done"),
        (&second, "ready"),
        (&held, "doing"),
    ] {
        assert!(
            page.contains(&format!("class=\"card {state}\" id=\"card-{id}\"")),
            "{page}"
        );
        assert!(page.contains(&format!("<span class=\"status {state}\">{state}</span>")));
    }
    let card = between(&page, &format!("id=\"card-{held}\""), "</a>");
    assert!(card.contains("blocked by 2"), "{card}");
    assert!(card.contains(">shop-tax<"), "{card}");
    assert_eq!(arrow(&page, &first, &second), Some("arrow met"));
    assert_eq!(arrow(&page, &first, &held), Some("arrow met"));
    assert_eq!(arrow(&page, &second, &held), Some("arrow"));
    assert_eq!(arrow(&page, &far, &held), Some("arrow between"));
    assert_eq!(page.matches("data-from=").count(), 4);
    assert!(!is_outside(&page, &far));
}

#[test]
fn graph_draws_the_direct_neighbours_a_filter_leaves_out_and_marks_them() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [completed] = add_steps(&mut client, "over", ["Completed"]);
    client.ok("plan.start", json!({"slug": "over"}));
    client.ok("task.set", json!({"id": completed, "status": "done"}));
    client.ok("plan.complete", json!({"slug": "over"}));
    let [step, after] = add_steps(&mut client, "now", ["Step", "After"]);
    let [beyond, near, apart] = add_steps(&mut client, "other", ["Beyond", "Near", "Apart"]);
    client.ok("task.set", json!({"id": step, "repo": "acme/shop"}));
    client.ok("task.set", json!({"id": after, "repo": "acme/reports"}));
    let loose = add_task(&mut client, json!({"title": "Loose", "blocked_by": [step]}));
    let last = add_task(&mut client, json!({"title": "Last", "blocked_by": [loose]}));
    block(&mut client, &near, [&beyond]);
    block(&mut client, &step, [&completed, &near]);
    block(&mut client, &after, [&step, &near]);
    let web = Web::start(daemon.socket());

    let all = web.page("/graph");
    let plan = web.page("/graph?plan=now");
    let repo = web.page("/graph?repo=Acme/Shop");

    assert_eq!(bands(&all), ["now", "other", "over", ""]);
    assert_eq!(titles(band(&all, "other")), ["Beyond", "Near", "Apart"]);
    assert!(is_outside(&all, &completed) && is_outside(&all, &loose));
    assert!(!is_outside(&all, &near));
    assert!(!all.contains(&format!("card-{last}")), "{all}");
    assert_eq!(bands(&plan), ["now", "other", "over", ""]);
    assert_eq!(titles(band(&plan, "other")), ["Near"]);
    assert!(is_outside(&plan, &near) && !is_outside(&plan, &after));
    assert!(!plan.contains(&format!("card-{apart}")), "{plan}");
    assert_eq!(titles(band(&repo, "now")), ["Step", "After"]);
    assert!(is_outside(&repo, &after) && !is_outside(&repo, &step));
    assert_eq!(arrow(&repo, &near, &after), Some("arrow between"));
    assert_eq!(arrow(&repo, &completed, &step), Some("arrow between met"));
    assert_eq!(arrow(&repo, &step, &loose), Some("arrow between"));
}

#[test]
fn graph_draws_a_cycle_and_marks_the_arrow_that_closes_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [first, second, own] = add_steps(&mut client, "now", ["First", "Second", "Own"]);
    let web = Web::start(daemon.socket());
    let sound = web.page("/graph");
    for (id, blocker) in [(&first, &second), (&second, &first), (&own, &own)] {
        block(&mut client, id, [blocker]);
    }

    let page = web.page("/graph");

    assert!(!sound.contains("cycle"), "{sound}");
    assert_eq!(titles(band(&page, "now")).len(), 3);
    assert_eq!(arrow(&page, &first, &second), Some("arrow"));
    assert_eq!(arrow(&page, &second, &first), Some("arrow closes"));
    assert_eq!(arrow(&page, &own, &own), Some("arrow closes"));
    assert!(page.contains("closes a cycle"), "{page}");
}

#[test]
fn graph_opens_a_task_in_the_panel_and_its_links_keep_the_filters() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [first, second] = add_steps(&mut client, "now", ["First", "Second"]);
    block(&mut client, &second, [&first]);
    let web = Web::start(daemon.socket());

    let page = web.page(&format!("/graph?plan=now&task={second}"));
    let unknown = web.page("/graph?task=nosuch");

    let link = |id: &str| format!("href=\"/graph?plan=now&#38;task={id}\"");
    assert!(card_tag(&page, &first).contains(&link(&first)), "{page}");
    assert!(card_tag(&page, &second).contains("aria-current=\"true\""));
    let panel = panel(&page);
    assert_in_order(
        panel,
        &[
            "href=\"/graph?plan=now\"",
            "Second",
            "Blocked by",
            &link(&first),
            "First",
        ],
    );
    assert!(unknown.contains("nosuch"), "{unknown}");
    assert_eq!(titles(&unknown), ["First", "Second"]);
}

#[test]
fn graph_and_board_link_to_each_other_with_the_same_filters() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [step] = add_steps(&mut client, "now", ["Step"]);
    let web = Web::start(daemon.socket());
    let query = format!("repo=a%26b&plan=now&finished=1&task={step}");

    for path in ["/", "/graph"] {
        let page = web.page(&format!("{path}?{query}"));

        let nav = between(&page, "<nav id=\"views\">", "</nav>");
        assert!(nav.contains("href=\"/?repo=a%26b&#38;plan=now\""), "{nav}");
        assert!(
            nav.contains("href=\"/graph?repo=a%26b&#38;plan=now\""),
            "{nav}"
        );
        assert!(
            page.contains(&format!("<form class=\"filters\" action=\"{path}\"")),
            "{page}"
        );
    }
    let plans = web.page("/plans");
    let nav = between(&plans, "<nav id=\"views\">", "</nav>");
    assert!(
        nav.contains("href=\"/\"") && nav.contains("href=\"/graph\""),
        "{nav}"
    );
}

#[test]
fn graph_says_when_it_is_empty_and_when_a_filter_matches_nothing() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_task(&mut client, json!({"title": "Loose", "repo": "acme/shop"}));
    let web = Web::start(daemon.socket());

    let empty = web.page("/graph");
    add_steps(&mut client, "idea", []);
    let [_, dropped] = add_steps(&mut client, "now", ["Step", "Given up"]);
    client.ok("task.set", json!({"id": dropped, "status": "dropped"}));
    let unmatched = web.page("/graph?repo=acme/shop");
    let both = web.page("/graph");

    assert!(empty.contains("nothing on the graph"), "{empty}");
    assert!(!empty.contains("acme/shop"), "{empty}");
    assert!(unmatched.contains("No task matches"), "{unmatched}");
    assert!(
        unmatched.contains("<a href=\"/graph\" hx-boost=\"true\">"),
        "{unmatched}"
    );
    assert_eq!(bands(&both), ["idea", "now"]);
    assert!(band(&both, "idea").contains("no steps"), "{both}");
}

#[test]
fn graph_escapes_what_it_shows_and_gives_a_long_title_its_full_text() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let bad = "</text></foreignObject></svg><script>x</script>\" onclick=\"x";
    let long = "Word ".repeat(80);
    client.ok(
        "plan.add",
        json!({"slug": "now", "title": bad,
               "steps": [{"title": bad, "repo": bad}, {"title": long.trim()}]}),
    );
    let web = Web::start(daemon.socket());

    let page = web.page("/graph");

    assert!(!page.contains("<script>"), "{page}");
    assert!(!page.contains("\" onclick"), "{page}");
    assert_eq!(page.matches("</svg>").count(), page.matches("<svg").count());
    assert!(page.matches("&#60;script&#62;x").count() >= 3, "{page}");
    assert!(page.contains(&format!("<span class=\"title\" title=\"{}\">", long.trim())));
}

#[test]
fn graph_of_one_plan_is_on_its_page_beside_the_board() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [far, farther] = add_steps(&mut client, "other", ["Far", "Farther"]);
    let [first, second, dropped] = add_steps(&mut client, "over", ["First", "Second", "Given up"]);
    block(&mut client, &far, [&farther]);
    block(&mut client, &second, [&first, &far]);
    client.ok("plan.start", json!({"slug": "over"}));
    client.ok("task.set", json!({"id": dropped, "status": "dropped"}));
    for id in [&first, &second] {
        client.ok("task.set", json!({"id": id, "status": "done"}));
    }
    client.ok("plan.complete", json!({"slug": "over"}));
    let web = Web::start(daemon.socket());

    let board = web.page(&format!("/plans/over?task={first}"));
    let graph = web.page(&format!("/plans/over/graph?task={first}&repo=ignored"));
    let unknown = web.get("/plans/nosuch/graph");

    assert_eq!(bands(&graph), ["over", "other"]);
    assert_eq!(titles(band(&graph, "over")), ["First", "Second"]);
    assert_eq!(titles(band(&graph, "other")), ["Far"]);
    assert!(is_outside(&graph, &far), "{graph}");
    assert_eq!(arrow(&graph, &far, &second), Some("arrow between"));
    let link = |id: &str| format!("href=\"/plans/over/graph?task={id}\"");
    assert_in_order(&graph, &["Overview", &link(&first), "Given up", "Replies"]);
    assert_in_order(
        panel(&graph),
        &["href=\"/plans/over/graph\"", "Blocks", &link(&second)],
    );
    for (page, current) in [(&board, "Board"), (&graph, "Graph")] {
        let switch = between(page, "<nav class=\"switch\"", "</nav>");
        assert!(
            switch.contains(&format!("href=\"/plans/over?task={first}\"")),
            "{switch}"
        );
        assert!(switch.contains(&link(&first)), "{switch}");
        let marked = between(switch, "aria-current=\"page\"", "</a>");
        assert!(marked.ends_with(current), "{switch}");
    }
    assert_eq!(unknown.status, 404);
}

/// How high the box of task `id` is in a graph.
fn box_height(page: &str, id: &str) -> i32 {
    let (before, _) = page.split_once(&format!("id=\"card-{id}\"")).unwrap();
    let (_, place) = before.rsplit_once("<foreignObject").unwrap();
    between(place, "height=\"", "\"").parse().unwrap()
}

#[test]
fn graph_gives_a_box_the_height_of_its_title() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let words = |count| "Several words ".repeat(count);
    let [short, middle, long, longer] = add_steps(
        &mut client,
        "now",
        ["Short", &words(4), &words(9), &words(90)],
    );
    let web = Web::start(daemon.socket());

    let page = web.page("/graph");

    let heights = [&short, &middle, &long, &longer].map(|id| box_height(&page, id));
    assert!(heights.is_sorted_by(|a, b| a < b), "{heights:?}");
    assert!(heights[3] < 2 * heights[2], "{heights:?}");
}

#[test]
fn graph_legend_explains_only_what_is_on_the_page() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [first, second] = add_steps(&mut client, "now", ["First", "Second"]);
    let [far] = add_steps(&mut client, "other", ["Far"]);
    block(&mut client, &second, [&first]);
    let web = Web::start(daemon.socket());
    let legend = |address: &str| {
        let page = web.page(address);
        between(&page, "<ul class=\"legend\">", "</ul>").to_owned()
    };

    let alone = legend("/graph");
    block(&mut client, &far, [&first]);
    let joined = legend("/graph");
    let filtered = legend("/graph?plan=now");

    assert!(!alone.contains("between plans"), "{alone}");
    assert!(!alone.contains("left out by this view"), "{alone}");
    assert!(joined.contains("between plans"), "{joined}");
    assert!(!joined.contains("left out by this view"), "{joined}");
    assert!(filtered.contains("between plans"), "{filtered}");
    assert!(filtered.contains("left out by this view"), "{filtered}");
}

#[test]
fn graph_titles_name_the_arrows_that_pass_them() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let [first] = add_steps(&mut client, "a", ["First"]);
    add_steps(&mut client, "b", ["Between"]);
    let [last] = add_steps(&mut client, "c", ["Last"]);
    block(&mut client, &last, [&first]);
    let web = Web::start(daemon.socket());

    let page = web.page("/graph");

    let passed = |slug| between(band(&page, slug), "data-passed=\"", "\"");
    assert_eq!(passed("a"), "");
    assert!(passed("b").parse::<i32>().is_ok_and(|x| x > 0), "{page}");
    assert_eq!(passed("b"), passed("c"));
}

/// Writes a note file for `id`, with the front matter of a plain open note but for `changes`.
fn write_note(vault: &Path, id: &str, changes: Value, body: &str) -> PathBuf {
    let mut meta = json!({
        "id": id, "kind": "review", "created": "2026-12-01T10:00:00Z", "status": "open",
        "repo": {"remote": "git@example.com:acme/shop.git", "worktree": "/src/shop-feat",
                 "branch": "feat"},
        "anchor": lines("lib/cart.rb", 39, 40, json!({})),
    });
    set_all(&mut meta, changes);
    let dir = vault.join("notes/test");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{id}.md"));
    std::fs::write(&file, format!("---\n{meta}\n---\n{body}\n")).unwrap();
    file
}

/// An anchor on lines of a file, with `changes`.
fn lines(path: &str, start: u32, end: u32, changes: Value) -> Value {
    let mut anchor = json!({"type": "range", "path": path, "start": start, "end": end,
                            "state": "ok", "snippet": "items.sum(&:price)\n"});
    set_all(&mut anchor, changes);
    anchor
}

fn set_all(object: &mut Value, changes: Value) {
    for (key, value) in changes.as_object().unwrap() {
        object[key] = value.clone();
    }
}

/// The `repo` of a note made in a worktree with this remote.
fn repo(remote: &str, worktree: &str) -> Value {
    json!({"remote": remote, "worktree": worktree, "branch": "feat"})
}

/// The ids of the notes on a page, in order.
fn notes(page: &str) -> Vec<&str> {
    let notes = page.split("<article class=\"note\" id=\"note-").skip(1);
    notes.map(|rest| rest.split_once('"').unwrap().0).collect()
}

/// The part of a page that shows note `id`.
fn note<'a>(page: &'a str, id: &str) -> &'a str {
    let start = format!("<article class=\"note\" id=\"note-{id}\"");
    let (_, rest) = page
        .split_once(&start)
        .unwrap_or_else(|| panic!("no note {id} in {page}"));
    rest.split("<article class=\"note\"").next().unwrap()
}

/// The choices of the filter called `name`, as they read.
fn choices<'a>(page: &'a str, name: &str) -> Vec<&'a str> {
    let select = between(page, &format!("<select name=\"{name}\">"), "</select>");
    let options = select.split("</option>").filter(|o| o.contains("<option"));
    options.map(|o| o.rsplit_once('>').unwrap().1).collect()
}

/// The value of the choice a filter shows.
fn chosen<'a>(page: &'a str, name: &str) -> &'a str {
    let select = between(page, &format!("<select name=\"{name}\">"), "</select>");
    let (before, _) = select.split_once("\" selected>").unwrap();
    before.rsplit_once("value=\"").unwrap().1
}

/// A vault with open and addressed notes of two repos and of a worktree without a remote.
fn vault_of_notes(vault: &Path) {
    let shop = |worktree| repo("git@example.com:acme/shop.git", worktree);
    let same = repo("https://example.com/Acme/Shop", "/src/shop-tax");
    let api = repo("ssh://git@example.com/acme/api.git/", "/src/api");
    let bare = repo("", "/src/demo");
    for (id, minute, status, repo) in [
        ("A", 1, "open", shop("/src/shop")),
        ("B", 2, "addressed", shop("/src/shop")),
        ("C", 3, "open", same),
        ("D", 4, "open", api.clone()),
        ("E", 5, "addressed", api),
        ("F", 6, "open", bare),
    ] {
        let created = format!("2026-12-01T10:0{minute}:00Z");
        let changes = json!({"created": created, "status": status, "repo": repo});
        write_note(vault, id, changes, "Text.");
    }
}

#[test]
fn notes_are_filtered_by_repo_and_status_alone_and_together() {
    let daemon = Daemon::start_with(vault_of_notes);
    let web = Web::start(daemon.socket());

    for (query, expected) in [
        ("", vec!["F", "D", "C", "A"]),
        ("?status=", vec!["F", "D", "C", "A"]),
        ("?status=open", vec!["F", "D", "C", "A"]),
        ("?status=addressed", vec!["E", "B"]),
        ("?status=all", vec!["F", "E", "D", "C", "B", "A"]),
        ("?repo=acme/shop", vec!["C", "A"]),
        ("?repo=ACME/shop&status=all", vec!["C", "B", "A"]),
        ("?repo=acme/api&status=addressed", vec!["E"]),
        ("?repo=/src/demo", vec!["F"]),
        ("?repo=/src/shop", vec![]),
        ("?repo=/SRC/demo", vec![]),
        ("?repo=acme/none&status=all", vec![]),
        ("?status=closed", vec![]),
    ] {
        let page = web.page(&format!("/notes{query}"));

        assert_eq!(notes(&page), expected, "{query}");
    }
}

#[test]
fn notes_page_offers_each_repo_once_and_counts_the_notes_of_the_chosen_one() {
    let daemon = Daemon::start_with(vault_of_notes);
    let web = Web::start(daemon.socket());

    let every = web.page("/notes");
    let shop = web.page("/notes?repo=acme/shop&status=addressed");
    let unknown = web.page("/notes?repo=acme/none&status=closed");

    let repos = ["All", "/src/demo", "acme/api", "Acme/Shop"];
    assert_eq!(choices(&every, "repo"), repos);
    assert_eq!(chosen(&every, "status"), "");
    assert_eq!(
        choices(&every, "status"),
        ["Open (4)", "Addressed (2)", "All (6)"]
    );
    assert_eq!(chosen(&shop, "repo"), "Acme/Shop");
    assert_eq!(chosen(&shop, "status"), "addressed");
    assert_eq!(
        choices(&shop, "status"),
        ["Open (2)", "Addressed (1)", "All (3)"]
    );
    assert_eq!(chosen(&unknown, "repo"), "acme/none");
    assert_eq!(chosen(&unknown, "status"), "closed");
}

#[test]
fn notes_of_a_listed_repo_are_grouped_and_found_by_its_listed_name() {
    let shop = Repo::new("shop");
    let feat = shop.path.with_file_name("shop-feat");
    git(
        &shop.path,
        &["worktree", "add", "-q", feat.to_str().unwrap()],
    );
    let remote = "git@example.com:acme/shop.git";
    let daemon = Daemon::start_with(|vault| {
        for (id, remote, worktree) in [
            ("A", "", feat.to_str().unwrap()),
            ("B", remote, "/src/deleted"),
            ("C", "git@example.com:acme/api.git", "/src/api"),
        ] {
            write_note(vault, id, json!({"repo": repo(remote, worktree)}), "");
        }
    });
    list_as_shop(&daemon, &shop);
    let web = Web::start(daemon.socket());

    let every = web.page("/notes");
    let by_new = web.page("/notes?repo=shop");
    let by_old = web.page("/notes?repo=acme/shop");

    assert_eq!(choices(&every, "repo"), ["All", "acme/api", "shop"]);
    assert_eq!(notes(&by_new), ["B", "A"]);
    assert_eq!(notes(&by_old), ["B", "A"]);
    assert_eq!(chosen(&by_old, "repo"), "shop");
}

#[test]
fn board_and_graph_find_a_listed_repo_by_its_old_name() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    add_task(&mut client, json!({"title": "Old", "repo": "acme/shop"}));
    add_task(&mut client, json!({"title": "Other", "repo": "acme/api"}));
    list_as_shop(&daemon, &shop);
    add_task(&mut client, json!({"title": "New", "repo": "shop"}));
    let web = Web::start(daemon.socket());

    let board = web.page("/?repo=acme/shop");
    let graph = web.page("/graph?repo=acme/shop");

    assert_eq!(titles(&board), ["Old", "New"]);
    assert_eq!(chosen(&board, "repo"), "shop");
    assert_eq!(chosen(&graph, "repo"), "shop");
}

#[test]
fn notes_made_in_the_same_second_are_newest_first_by_their_ids() {
    // Enough of them that the order in which they are read is not the right one by chance.
    let mut ids: Vec<String> = (10..30).map(|n| format!("N{n}")).collect();
    let daemon = Daemon::start_with(|vault| {
        for id in &ids {
            write_note(vault, id, json!({}), "");
        }
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");

    ids.reverse();
    assert_eq!(notes(&page), ids);
}

#[test]
fn note_names_its_worktree_once_when_that_stands_for_the_repo() {
    let daemon = Daemon::start_with(|vault| {
        write_note(vault, "A", json!({"repo": repo("", "/src/demo")}), "");
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");

    let note = note(&page, "A");
    assert_eq!(note.matches("demo").count(), 1, "{note}");
    assert!(note.contains(">/src/demo<"), "{note}");
}

#[test]
fn note_shows_where_it_is_its_code_its_text_and_its_replies() {
    let snippet = "\n\n  items.sum(&:price)\n    .then { |t| t - 1 }\n";
    let daemon = Daemon::start_with(|vault| {
        let replies = json!([
            {"author": "claude", "at": "2026-12-01T11:00:00Z", "body": "Staged `a fixup`."},
            {"author": "anton", "at": "2026-12-01T12:00:00Z", "body": "*Thanks.*"},
        ]);
        let anchor = lines("lib/cart.rb", 39, 42, json!({"snippet": snippet}));
        let changes = json!({"anchor": anchor, "replies": replies});
        write_note(vault, "A", changes, "Drops the **discount**.");
        let one = lines("lib/tax.rb", 7, 7, json!({}));
        write_note(vault, "B", json!({"anchor": one, "kind": "question"}), "");
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");

    let several = note(&page, "A");
    assert_in_order(
        several,
        &[
            "<h2>lib/cart.rb:39-42</h2>",
            "<span class=\"status open\">open</span>",
            "acme/shop",
            "feat",
            "title=\"/src/shop-feat\">shop-feat<",
            "2026-12-01 10:00 UTC",
            "<code>\n\n  items.sum(&#38;:price)\n    .then { |t| t - 1 }\n</code>",
            "Drops the <strong>discount</strong>.",
            "claude",
            "2026-12-01 11:00 UTC",
            "Staged <code>a fixup</code>.",
            "anton",
            "<em>Thanks.</em>",
        ],
    );
    assert!(!several.contains("review"), "{several}");
    assert!(!several.contains("commit"), "{several}");
    assert!(!several.contains("moved"), "{several}");
    let one = note(&page, "B");
    assert!(one.contains("<h2>lib/tax.rb:7</h2>"), "{one}");
    assert!(one.contains("question"), "{one}");
}

#[test]
fn note_on_a_commit_names_it_and_what_the_note_is_on() {
    let rev = "4f2a9c1e07d35b8a6c9e1f20a7b4c8d3e5f60718";
    let pin = json!({"rev": rev, "subject": "Apply discounts first", "state": "ok"});
    let anchor = |mut anchor: Value| {
        set_all(&mut anchor, pin.clone());
        json!({"anchor": anchor})
    };
    let daemon = Daemon::start_with(|vault| {
        let pinned = anchor(lines("lib/cart.rb", 3, 4, json!({})));
        write_note(vault, "A", pinned, "");
        let file = anchor(json!({"type": "file", "path": "lib/cart.rb"}));
        write_note(vault, "B", file, "");
        let message = anchor(json!({"type": "message", "snippet": "Apply it all\n"}));
        write_note(vault, "C", message, "");
        let untold = json!({"type": "file", "path": "a", "rev": "abc", "state": "ok"});
        write_note(vault, "D", json!({"anchor": untold}), "");
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");

    let commit = "title=\"4f2a9c1e07d35b8a6c9e1f20a7b4c8d3e5f60718\">4f2a9c1</code>";
    let subject = "Apply discounts first";
    assert_in_order(
        note(&page, "A"),
        &["<h2>lib/cart.rb:3-4</h2>", commit, subject, "items.sum"],
    );
    let file = note(&page, "B");
    assert_in_order(
        file,
        &["<h2>lib/cart.rb</h2>", "the whole file", commit, subject],
    );
    assert!(!file.contains("<pre"), "{file}");
    assert_in_order(
        note(&page, "C"),
        &["<h2>Commit message</h2>", commit, subject, "Apply it all"],
    );
    assert!(note(&page, "D").contains(">abc</code>"), "{page}");
}

#[test]
fn note_whose_anchor_was_lost_says_what_may_have_changed() {
    let rev = json!({"rev": "4f2a9c1e07", "subject": "Gone"});
    let anchor = |kind: &str, state: &str| {
        let mut anchor = match kind {
            "range" => lines("lib/cart.rb", 3, 4, json!({})),
            "file" => json!({"type": "file", "path": "lib/cart.rb"}),
            _ => json!({"type": "message", "snippet": "Gone\n"}),
        };
        set_all(&mut anchor, rev.clone());
        set_all(&mut anchor, json!({"state": state}));
        json!({"anchor": anchor})
    };
    let cases = [
        ("A", "range", "drifted", "The lines may have moved"),
        ("B", "range", "orphaned", "The lines may have moved"),
        ("C", "file", "orphaned", "The file may have changed"),
        ("D", "message", "drifted", "The message may have changed"),
        ("E", "message", "orphaned", "The message may have changed"),
    ];
    let daemon = Daemon::start_with(|vault| {
        for (id, kind, state, _) in cases {
            write_note(vault, id, anchor(kind, state), "");
        }
        write_note(vault, "F", anchor("range", "ok"), "");
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");

    for (id, kind, state, warning) in cases {
        let note = note(&page, id);
        let is_off = note.contains("no longer on the branch");

        assert!(note.contains(warning), "{kind} {state}: {note}");
        assert_eq!(is_off, state == "orphaned", "{kind} {state}: {note}");
    }
    assert!(!note(&page, "F").contains("may have"), "{page}");
}

#[test]
fn note_shows_hostile_text_as_text() {
    let bad = "<script>alert(1)</script>";
    let snippet = format!("</code></pre>{bad}\n");
    let daemon = Daemon::start_with(|vault| {
        let pin = json!({"rev": bad, "subject": bad, "snippet": snippet});
        let mut from = repo("", &format!("/src/{bad}"));
        from["branch"] = json!(bad);
        let anchor = lines(&format!("lib/{bad}.rb"), 1, 1, pin);
        let changes = json!({"kind": bad, "repo": from, "anchor": anchor,
                             "replies": [{"author": bad, "at": bad, "body": HOSTILE}]});
        write_note(vault, "A", changes, HOSTILE);
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");

    assert_hostile_text_is_harmless(&page);
    let note = note(&page, "A");
    assert!(
        note.contains("&#60;/code&#62;&#60;/pre&#62;&#60;script&#62;"),
        "{note}"
    );
    assert_eq!(note.matches("</pre>").count(), 1, "{note}");
}

#[test]
fn notes_page_says_why_it_is_empty() {
    let empty = Daemon::start();
    let done = Daemon::start_with(|vault| {
        write_note(vault, "A", json!({"status": "addressed"}), "");
        write_note(vault, "B", json!({"status": "addressed"}), "");
        let copied = write_note(vault, "C", json!({"status": "addressed"}), "");
        std::fs::copy(&copied, copied.with_file_name("copy.md")).unwrap();
    });
    let empty = Web::start(empty.socket());
    let done = Web::start(done.socket());

    let none = empty.page("/notes");
    let all_addressed = done.page("/notes?repo=acme/shop");
    let unmatched = done.page("/notes?repo=acme/none");
    let unknown = done.page("/notes?status=closed");

    assert!(none.contains("There are no review notes."), "{none}");
    assert_in_order(
        &all_addressed,
        &[
            "No note is open.",
            "href=\"/notes?repo=acme%2Fshop&#38;status=addressed\"",
            "Show the 2 addressed",
        ],
    );
    for page in [unmatched, unknown] {
        assert_in_order(
            &page,
            &["No note matches this filter.", "href=\"/notes?status=all\""],
        );
    }
}

#[test]
fn notes_with_one_id_are_named_by_their_files_beside_the_others() {
    let mut files = Vec::new();
    let daemon = Daemon::start_with(|vault| {
        let first = write_note(vault, "A", json!({}), "");
        let copy = first.with_file_name("copy & A.md");
        std::fs::copy(&first, &copy).unwrap();
        write_note(vault, "B", json!({}), "");
        files.push(first.file_name().unwrap().to_str().unwrap().to_owned());
        files.push("copy &#38; A.md".to_owned());
    });
    let web = Web::start(daemon.socket());

    let page = web.page("/notes");
    let addressed = web.page("/notes?status=addressed");
    let elsewhere = web.page("/notes?repo=acme/none");

    assert_eq!(notes(&page), ["B"]);
    let unreadable = between(&page, "<ul class=\"unreadable\">", "</ul>");
    assert_eq!(unreadable.matches("<li>").count(), 2, "{unreadable}");
    for file in files {
        assert!(unreadable.contains(&file), "{file}: {unreadable}");
    }
    assert_eq!(
        choices(&page, "status"),
        ["Open (3)", "Addressed (0)", "All (3)"]
    );
    assert!(!addressed.contains("unreadable"), "{addressed}");
    let both = ["class=\"unreadable\"", "No note matches this filter."];
    assert_in_order(&elsewhere, &both);
}

/// Answers each request on `loomd` with the field and value that `respond` gives for it.
fn respond_with(
    loomd: UnixListener,
    respond: impl Fn(&Value) -> (&'static str, Value) + Clone + Send + 'static,
) {
    for stream in loomd.incoming() {
        let (mut stream, respond) = (stream.unwrap(), respond.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
                let (field, value) = respond(&request);
                answer(&mut stream, &request, field, value);
            }
        });
    }
}

#[test]
fn notes_removed_or_broken_while_the_page_loads_do_not_take_it_down() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let broken = dir.path().join("broken.md");
    std::fs::write(&broken, "").unwrap();
    let file = dir.path().join("gone.md");
    let entry = |id: &str, file: &Path| json!({"id": id, "file": file, "status": "open"});
    let list = json!([
        entry("REMOVED", &file),
        entry("DELETED", &file),
        entry("BROKEN", &broken)
    ]);
    std::thread::spawn(move || {
        respond_with(loomd, move |request| {
            let error = |code: i64, message: &str| {
                let message = message.to_owned();
                ("error", json!({"code": code, "message": message}))
            };
            match request["params"]["id"].as_str() {
                None => ("result", list.clone()),
                Some("REMOVED") => error(-32001, "no note has id REMOVED"),
                Some("DELETED") => error(-32004, "No such file or directory"),
                Some(_) => error(-32004, "bad front matter: <line 3>"),
            }
        });
    });
    let web = Web::start(&socket);

    let page = web.page("/notes");

    assert_eq!(page.matches("<li>").count(), 1, "{page}");
    assert_in_order(
        &page,
        &[
            broken.to_str().unwrap(),
            "bad front matter: &#60;line 3&#62;",
        ],
    );
    assert_eq!(
        choices(&page, "status"),
        ["Open (1)", "Addressed (0)", "All (1)"]
    );
}

#[test]
fn notes_page_takes_five_seconds_at_most_for_its_list_and_its_notes_together() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        respond_with(loomd, |_| {
            std::thread::sleep(Duration::from_secs(3));
            let entry = json!({"id": "A", "file": "/a.md", "status": "open"});
            ("result", json!([entry]))
        });
    });
    let web = Web::start(&socket);

    let started = Instant::now();
    let response = web.get("/notes");
    let waited = started.elapsed().as_secs_f32();

    assert_eq!(response.status, 503, "{}", response.body);
    assert!((4.5..5.9).contains(&waited), "gave up after {waited} s");
}

/// The requests that arrive before `loom web` pauses, which it does while it waits for answers.
fn requests_at_once(requests: &Receiver<Value>) -> Vec<Value> {
    let mut batch = vec![requests.recv_timeout(Duration::from_secs(4)).unwrap()];
    while let Ok(more) = requests.recv_timeout(Duration::from_millis(200)) {
        batch.push(more);
    }
    batch
}

#[test]
fn notes_page_asks_for_at_most_eight_notes_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let pages = page_connections(loomd);
    let web = Web::start(&socket);
    let entry = |id| json!({"id": id, "file": "/gone.md", "status": "open"});
    let list: Value = (0..20).map(|n| entry(n.to_string())).collect();
    let counting = std::thread::spawn(move || {
        let (mut stream, asked) = pages.recv().unwrap();
        let (sender, requests) = channel();
        let lines = BufReader::new(stream.try_clone().unwrap()).lines();
        std::thread::spawn(move || {
            for line in lines {
                let request = serde_json::from_str(&line.unwrap()).unwrap();
                sender.send(request).unwrap();
            }
        });
        answer(&mut stream, &asked, "result", list);
        let mut sizes = Vec::new();
        while sizes.iter().sum::<usize>() < 20 {
            let batch = requests_at_once(&requests);
            for request in &batch {
                let gone = json!({"code": -32001, "message": "no such note"});
                answer(&mut stream, request, "error", gone);
            }
            sizes.push(batch.len());
        }
        sizes
    });

    let page = web.page("/notes");
    let sizes = counting.join().unwrap();

    assert!(sizes.iter().all(|size| *size <= 8), "{sizes:?}");
    assert!(page.contains("There are no review notes."), "{page}");
}

/// What `/events` says, message by message, as a browser hears it.
struct Heard {
    messages: Receiver<Value>,
    stream: TcpStream,
}

impl Heard {
    fn next(&self) -> Value {
        let message = self.messages.recv_timeout(Duration::from_secs(8));
        message.expect("no message from /events")
    }

    /// The next message that says loomd is there, or that it is away.
    fn next_with_loomd(&self, there: bool) -> Value {
        loop {
            let message = self.next();
            if message["loomd"] == there {
                return message;
            }
        }
    }

    /// The last message, once a while has passed without another, and how many there were.
    fn last(&self) -> (Value, usize) {
        let (mut last, mut count) = (self.next(), 1);
        while let Ok(message) = self.messages.recv_timeout(Duration::from_millis(1500)) {
            (last, count) = (message, count + 1);
        }
        (last, count)
    }
}

impl Web {
    fn listen(&self) -> Heard {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        write!(
            stream,
            "GET /events HTTP/1.1\r\nHost: {}\r\n\r\n",
            self.address
        )
        .unwrap();
        let (sender, messages) = channel();
        let lines = BufReader::new(stream.try_clone().unwrap()).lines();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                if let Some(data) = line.strip_prefix("data: ") {
                    let _ = sender.send(serde_json::from_str(data).unwrap());
                }
            }
        });
        Heard { messages, stream }
    }

    /// Listens, and waits until `loom web` follows loomd, so that a change from now on is heard.
    fn follow(&self) -> (Heard, Value) {
        let heard = self.listen();
        let first = heard.next_with_loomd(true);
        (heard, first)
    }

    /// How many files and connections the server has open.
    fn open_files(&self) -> usize {
        let files = std::fs::read_dir(format!("/proc/{}/fd", self.child.id()));
        files.unwrap().count()
    }
}

/// The version of the vault a page says it was made from.
fn version(page: &str) -> &str {
    between(page, "data-version=\"", "\"")
}

#[test]
fn events_are_a_stream_only_this_machine_can_open() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());

    let refused = web.send("GET", "/events", &["evil.example"]);
    let mut stream = TcpStream::connect(&web.address).unwrap();
    write!(stream, "GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let lines = BufReader::new(stream).lines().map_while(Result::ok);
    let head: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();

    assert_eq!(refused.status, 403);
    assert!(head[0].contains(" 200 "), "{head:?}");
    for header in ["content-type: text/event-stream", "cache-control: no-store"] {
        assert!(head.iter().any(|line| line == header), "{head:?}");
    }
}

#[test]
fn events_tell_every_listener_of_a_change_through_loomd_and_of_one_in_a_file() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());
    let (one, start) = web.follow();
    let other = web.listen();
    other.next();

    add_plan(&mut daemon.client(), "now", "The new one", json!([]));
    let (added, _) = one.last();
    let page = web.page("/plans");
    let file = daemon.vault().join("plans/now.md");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("The new one", "The renamed one")).unwrap();
    let (renamed, _) = one.last();

    assert_ne!(added["version"], start["version"]);
    assert_eq!(added["version"], version(&page));
    assert_ne!(renamed["version"], added["version"]);
    assert_eq!(other.last().0, renamed);
    assert!(web.page("/plans").contains("The renamed one"));
}

#[test]
fn events_gather_a_burst_of_changes_into_a_few_messages() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let web = Web::start(daemon.socket());
    let (heard, _) = web.follow();

    for n in 0..50 {
        add_plan(&mut client, &format!("plan-{n}"), "One of many", json!([]));
    }
    let (last, count) = heard.last();

    assert!(count <= 10, "{count} messages");
    let page = web.page("/plans");
    assert_eq!(last["version"], version(&page));
    assert_eq!(page.matches("One of many").count(), 50);
}

#[test]
fn page_that_was_loading_during_a_change_has_the_version_from_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let (subscribed, subscriber) = channel::<(UnixStream, Value)>();
    let (asked, page_call) = channel::<(UnixStream, Value)>();
    std::thread::spawn(move || {
        for stream in loomd.incoming() {
            let (stream, subscribed, asked) = (stream.unwrap(), subscribed.clone(), asked.clone());
            std::thread::spawn(move || {
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    let is_subscribe = request["method"] == "subscribe";
                    let to = if is_subscribe { &subscribed } else { &asked };
                    let _ = to.send((stream.try_clone().unwrap(), request));
                }
            });
        }
    });
    let web = Web::start(&socket);
    let (mut events, request) = subscriber.recv_timeout(Duration::from_secs(4)).unwrap();
    answer(&mut events, &request, "result", Value::Null);
    let (heard, before) = web.follow();

    let page = std::thread::scope(|scope| {
        let loading = scope.spawn(|| web.page("/plans"));
        let (mut pages, call) = page_call.recv_timeout(Duration::from_secs(4)).unwrap();
        let event = json!({"jsonrpc": "2.0", "method": "plan.changed", "params": {}});
        writeln!(events, "{event}").unwrap();
        assert_ne!(heard.next()["version"], before["version"]);
        answer(&mut pages, &call, "result", json!([]));
        loading.join().unwrap()
    });

    assert_eq!(before["version"], version(&page));
}

#[test]
fn events_say_when_loomd_is_away_and_have_a_new_version_once_it_is_back() {
    let mut daemon = Daemon::start();
    daemon.kill();
    let web = Web::start(daemon.socket());
    let heard = web.listen();

    let before = heard.next();
    daemon.start_again();
    let started = heard.next_with_loomd(true);
    daemon.kill();
    heard.next_with_loomd(false);
    daemon.start_again();
    let back = heard.next_with_loomd(true);

    assert_eq!(before["loomd"], false);
    assert_ne!(started["version"], before["version"]);
    assert_ne!(back["version"], started["version"]);
}

#[test]
fn events_try_loomd_again_when_it_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let loomd = UnixListener::bind(&socket).unwrap();
    let (accepted, connections) = channel();
    std::thread::spawn(move || {
        for stream in loomd.incoming() {
            let _ = accepted.send(stream.unwrap());
        }
    });
    let web = Web::start(&socket);
    let heard = web.listen();

    let next = || connections.recv_timeout(Duration::from_secs(8)).unwrap();
    let _hanging = next();
    let first = heard.next();
    let mut stream = next();
    let mut line = String::new();
    BufReader::new(stream.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let request = serde_json::from_str(&line).unwrap();
    answer(&mut stream, &request, "result", Value::Null);

    assert_eq!(first["loomd"], false);
    heard.next_with_loomd(true);
}

#[test]
fn events_let_go_of_a_listener_that_left() {
    let daemon = Daemon::start();
    let web = Web::start(daemon.socket());
    let (heard, _) = web.follow();
    let before = web.open_files();

    let left: Vec<Heard> = (0..20).map(|_| web.listen()).collect();
    for listener in &left {
        listener.next();
        listener.stream.shutdown(std::net::Shutdown::Both).unwrap();
    }
    add_plan(&mut daemon.client(), "now", "A change", json!([]));
    heard.last();

    let after = web.open_files();
    assert!(after < before + 5, "{before} open before, {after} after");
}

#[test]
fn page_has_another_version_after_loom_web_restarts() {
    let daemon = Daemon::start();
    let versions = [0, 1].map(|_| {
        let web = Web::start(daemon.socket());
        let (_heard, first) = web.follow();
        assert_eq!(first["version"], version(&web.page("/plans")));
        first["version"].clone()
    });

    assert_ne!(versions[0], versions[1]);
}

#[test]
fn page_that_failed_has_no_version_and_one_that_is_gone_has() {
    let mut daemon = Daemon::start();
    let web = Web::start(daemon.socket());
    let (heard, _) = web.follow();

    let gone = web.get("/plans/gone");
    daemon.kill();
    let away = web.get("/plans");
    let last = heard.next_with_loomd(false);

    assert_eq!(gone.status, 404);
    assert_eq!(last["version"], version(&gone.body));
    assert_eq!(away.status, 503);
    assert_eq!(version(&away.body), "");
}
