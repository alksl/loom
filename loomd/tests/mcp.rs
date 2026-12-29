//! Drives `loom mcp` over stdio the way Claude Code does, against the real `loomd` on a temp
//! socket and vault, with a temp git repo as the bridge's cwd.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);
/// How long a bridge holds a push, and then waits between two, in milliseconds.
const PACE: &str = "50,100";
/// Long enough for a stray notification to arrive if the bridge were going to send one, so it has
/// to stay well above both numbers in [`PACE`].
const QUIET: Duration = Duration::from_millis(400);
const CART: &str = "class Cart\n  def total\n    items.sum(&:price)\n  end\nend\n";

struct Daemon {
    child: Child,
}

impl Daemon {
    fn start(dir: &Path) -> Daemon {
        let socket = dir.join("loomd.sock");
        let mut child = Command::new(env!("CARGO_BIN_EXE_loomd"))
            .arg("--socket")
            .arg(&socket)
            .arg("--vault")
            .arg(dir.join("vault"))
            .arg("--db")
            .arg(dir.join("index.db"))
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + WAIT;
        while UnixStream::connect(&socket).is_err() {
            assert!(child.try_wait().unwrap().is_none(), "loomd exited");
            assert!(Instant::now() < deadline, "loomd never bound its socket");
            std::thread::sleep(Duration::from_millis(10));
        }
        Daemon { child }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One request to loomd on a fresh connection, as nvim would make it.
fn loomd_call(dir: &Path, method: &str, params: Value) -> Value {
    let mut stream = UnixStream::connect(dir.join("loomd.sock")).unwrap();
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    stream.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let mut response: Value = serde_json::from_str(&line).unwrap();
    assert!(response.get("error").is_none(), "{method}: {response}");
    response["result"].take()
}

/// Where the environment names a session's inbox.
const INBOX: &str = "CLAUDE_CODE_MESSAGING_SOCKET";

/// The inbox Claude Code keeps for a session: it reads each connection to its end, then closes it.
struct Inbox {
    pushes: mpsc::Receiver<Value>,
}

impl Inbox {
    fn listen(path: &Path) -> Inbox {
        let listener = UnixListener::bind(path).unwrap();
        let (tx, pushes) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut line = String::new();
                stream.unwrap().read_to_string(&mut line).unwrap();
                if tx.send(push(&line)).is_err() {
                    return;
                }
            }
        });
        Inbox { pushes }
    }
}

/// The push in a line posted to an inbox, as its `content` and the `meta` its last line carries.
fn push(line: &str) -> Value {
    assert!(line.ends_with('\n') && line.lines().count() == 1, "{line}");
    let mut message: Value = serde_json::from_str(line).unwrap();
    let text = message["message"]["content"].take();
    assert_eq!(
        message,
        json!({"type": "user", "message": {"role": "user", "content": null}})
    );
    let content = text
        .as_str()
        .unwrap()
        .strip_prefix("<cross-session-message from-name=\"loom\">\n")
        .and_then(|rest| rest.strip_suffix("</cross-session-message>"))
        .unwrap_or_else(|| panic!("not wrapped: {text}"));
    let (_, attributes) = content.trim_end().rsplit_once(") ").unwrap();
    let meta: Value = serde_json::from_str(attributes).unwrap();
    json!({"content": content, "meta": meta})
}

/// `loom mcp` in `cwd`, finding loomd at `<dir>/loomd.sock`.
struct Bridge {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
    inbox: Inbox,
    next_id: u64,
}

impl Bridge {
    /// Spawned and initialized the way Claude Code does it today.
    fn start(dir: &Path, cwd: &Path) -> Bridge {
        let mut bridge = Bridge::spawn(dir, cwd);
        bridge.initialize("2025-06-18");
        bridge
    }

    /// Started with its pushes at `pace`, or at the pace sessions get when that is `None`.
    fn start_at_pace(dir: &Path, cwd: &Path, pace: Option<&str>) -> Bridge {
        let mut bridge = Bridge::spawn_at_pace(dir, cwd, pace);
        bridge.initialize("2025-06-18");
        bridge
    }

    /// Spawned, with no handshake yet.
    fn spawn(dir: &Path, cwd: &Path) -> Bridge {
        Bridge::spawn_at_pace(dir, cwd, Some(PACE))
    }

    /// Started with `labels` as its `LOOM_LABELS`.
    fn start_labelled(dir: &Path, cwd: &Path, labels: &str) -> Bridge {
        let vars = [("LOOM_TEST_PUSH_PACE", PACE), ("LOOM_LABELS", labels)];
        let mut bridge = Bridge::spawn_with(dir, cwd, &vars);
        bridge.initialize("2025-06-18");
        bridge
    }

    fn spawn_at_pace(dir: &Path, cwd: &Path, pace: Option<&str>) -> Bridge {
        let pace = pace.map(|pace| ("LOOM_TEST_PUSH_PACE", pace));
        Bridge::spawn_with(dir, cwd, pace.as_slice())
    }

    /// Spawned with `vars` set, no labels of the developer's own session, and an inbox of its own
    /// in place of that session's, which no test may reach.
    fn spawn_with(dir: &Path, cwd: &Path, vars: &[(&str, &str)]) -> Bridge {
        static INBOXES: AtomicU64 = AtomicU64::new(0);
        let number = INBOXES.fetch_add(1, Ordering::Relaxed);
        let inbox = dir.join(format!("inbox-{number}.sock"));
        let listening = Inbox::listen(&inbox);
        let mut child = Command::new(env!("CARGO_BIN_EXE_loom"))
            .arg("mcp")
            .current_dir(cwd)
            .env_remove("LOOM_LABELS")
            .env_remove("CLAUDE_CODE_MESSAGING_TOKEN")
            .env(INBOX, inbox)
            .env("LOOM_SOCKET", dir.join("loomd.sock"))
            .envs(vars.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { return };
                let value = serde_json::from_str(&line).expect("loom mcp writes one JSON per line");
                if tx.send(value).is_err() {
                    return;
                }
            }
        });
        Bridge {
            child,
            stdin: Some(stdin),
            lines,
            inbox: listening,
            next_id: 0,
        }
    }

    /// The `initialize` result for `version`, after checking the bridge offers tools and nothing
    /// experimental, and sending `initialized`.
    fn initialize(&mut self, version: &str) -> Value {
        let init = self.request(
            "initialize",
            json!({"protocolVersion": version, "capabilities": {},
                   "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert!(
            init["result"]["capabilities"]["experimental"].is_null(),
            "{init}"
        );
        assert!(
            init["result"]["capabilities"]["tools"].is_object(),
            "{init}"
        );
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        init["result"].clone()
    }

    fn send(&mut self, message: Value) {
        self.stdin
            .as_mut()
            .expect("stdin is open")
            .write_all(format!("{message}\n").as_bytes())
            .unwrap();
    }

    /// The response to a request.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params);
        self.response(id)
    }

    /// Sends a request without waiting for its response, and returns its id.
    fn send_request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn response(&mut self, id: Value) -> Value {
        let message = self.lines.recv_timeout(WAIT).expect("no response");
        assert_eq!(message["id"], id, "{message}");
        message
    }

    /// A tool's result: its text parsed as JSON, or `Err` with the text when it is an error.
    fn tool(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        if result["isError"] == true {
            Err(text.to_owned())
        } else {
            Ok(serde_json::from_str(text).expect("a tool returns JSON"))
        }
    }

    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        self.tool(name, arguments)
            .unwrap_or_else(|e| panic!("{name} failed: {e}"))
    }

    /// The next push, as the `content` and `meta` of its `params`.
    fn notification(&mut self) -> Value {
        let params = self.inbox.pushes.recv_timeout(WAIT).expect("no push");
        json!({"params": params})
    }

    /// The next `n` pushes, each as its `content` and `meta`, whether they come alone or merged.
    fn pushes(&mut self, n: usize) -> Vec<Value> {
        let mut pushes = Vec::new();
        while pushes.len() < n {
            pushes.extend(parts(&self.notification()["params"]));
        }
        assert_eq!(pushes.len(), n, "{pushes:?}");
        pushes
    }

    /// Closes stdin, as Claude Code does when the session ends, and waits for a clean exit.
    fn close(&mut self) {
        self.stdin = None;
        self.wait_for_exit();
    }

    /// Sends `signal` by name, as Claude Code may stop a server, and waits for a clean exit.
    fn kill(&mut self, signal: &str) {
        self.signal(signal);
        self.wait_for_exit();
    }

    fn signal(&self, signal: &str) {
        let pid = self.child.id().to_string();
        let status = Command::new("kill")
            .args(["-s", signal, &pid])
            .status()
            .unwrap();
        assert!(status.success(), "kill -s {signal} {pid}");
    }

    /// Ends the bridge without letting it clean up, as a crash does.
    fn crash(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn wait_for_exit(&mut self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "loom mcp exited with {status}");
                return;
            }
            assert!(Instant::now() < deadline, "loom mcp kept running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn no_notification(&mut self) {
        if let Ok(push) = self.inbox.pushes.recv_timeout(QUIET) {
            panic!("unexpected push: {push}");
        }
        if let Ok(message) = self.lines.try_recv() {
            panic!("unexpected message: {message}");
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Runs git in `dir`, isolated from the user's git config, and returns trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repo `<dir>/<name>` whose origin is `acme/<name>`, with `lib/cart.rb` committed as "Add the
/// cart".
fn repo(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.join("lib")).unwrap();
    let path = path.canonicalize().unwrap();
    git(&path, &["init", "-q", "-b", "feat"]);
    let remote = format!("git@example.com:acme/{name}.git");
    git(&path, &["remote", "add", "origin", &remote]);
    std::fs::write(path.join("lib/cart.rb"), CART).unwrap();
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "-m", "Add the cart"]);
    path
}

/// A linked worktree of `repo` at `<dir>/<name>`, on a new branch `name`.
fn linked(repo: &Path, dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    git(
        repo,
        &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
    );
    path.canonicalize().unwrap()
}

fn add_cart_note(dir: &Path, worktree: &Path) -> Value {
    let anchor = json!({"type": "range", "path": "lib/cart.rb", "start": 3, "end": 3,
                        "snippet": "    items.sum(&:price)\n"});
    loomd_call(
        dir,
        "note.add",
        json!({"worktree": worktree, "anchor": anchor, "body": "Discount is lost.\n"}),
    )
}

#[test]
fn mcp_lists_the_tools_and_each_forwards_to_loomd() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let note = add_cart_note(dir.path(), &shop);
    add_cart_note(dir.path(), &other);
    let id = note["id"].as_str().unwrap();
    let mut bridge = Bridge::start(dir.path(), &shop.join("lib"));

    let tools = bridge.request("tools/list", json!({}));
    let names: BTreeSet<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let expected = [
        "document_append",
        "document_comment",
        "document_comment_done",
        "document_edit",
        "document_get",
        "labels_list",
        "labels_release",
        "labels_take",
        "message_get",
        "message_reply",
        "message_send",
        "messages_list",
        "messages_read",
        "note_get",
        "note_reply",
        "note_set_status",
        "notes_follow",
        "notes_list",
        "notes_refresh",
        "notes_unfollow",
        "plan_add",
        "plan_archive",
        "plan_complete",
        "plan_expand",
        "plan_get",
        "plan_goal_check",
        "plan_reply",
        "plan_set",
        "plan_start",
        "plans_list",
        "repos_list",
        "task_add",
        "task_claim",
        "task_comment_done",
        "task_done",
        "task_get",
        "task_release",
        "task_reply",
        "task_request_done",
        "task_research",
        "task_research_edit",
        "task_set",
        "tasks_follow",
        "tasks_list",
        "tasks_unfollow",
        "tasks_wait",
        "worktree_get",
    ];
    assert_eq!(names, BTreeSet::from(expected));

    let listed = bridge.ok("notes_list", json!({}));
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["id"], id);
    let all = bridge.ok("notes_list", json!({"worktree": other}));
    assert_ne!(all[0]["id"], id);

    std::fs::write(shop.join("lib/cart.rb"), format!("# frozen\n{CART}")).unwrap();
    let got = bridge.ok("note_get", json!({"id": id}));
    assert_eq!(got["note"], note);
    assert_eq!(got["now"]["anchor"]["start"], 4, "{got}");
    assert_eq!(got["now"]["anchor"]["state"], "ok", "{got}");
    assert_eq!(got["now"]["code"], "    items.sum(&:price)\n");

    let refreshed = bridge.ok("notes_refresh", json!({}));
    assert_eq!(refreshed["changed"][0]["anchor"]["start"], 4, "{refreshed}");
    assert_eq!(refreshed["failed"], json!([]));

    let replied = bridge.ok("note_reply", json!({"id": id, "body": "Staged a fix."}));
    assert_eq!(replied["replies"][0]["author"], "claude");
    assert_eq!(replied["replies"][0]["body"], "Staged a fix.");
    assert_eq!(replied["body"], "Discount is lost.\n");

    let addressed = bridge.ok("note_set_status", json!({"id": id, "status": "addressed"}));
    assert_eq!(addressed["status"], "addressed");

    let missing = bridge.tool("note_get", json!({"id": "01MISSING"}));
    assert!(missing.unwrap_err().contains("no note has id 01MISSING"));
}

#[test]
fn mcp_note_get_reads_a_pinned_anchor_from_its_commit() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let head = git(&shop, &["rev-parse", "HEAD"]);
    let anchor = json!({"type": "range", "path": "lib/cart.rb", "start": 3, "end": 3,
                        "rev": head, "snippet": "    items.sum(&:price)\n"});
    let note = loomd_call(
        dir.path(),
        "note.add",
        json!({"worktree": shop, "anchor": anchor, "body": "x\n"}),
    );
    std::fs::write(shop.join("lib/cart.rb"), "# rewritten\n").unwrap();
    let mut bridge = Bridge::start(dir.path(), &shop);

    let got = bridge.ok("note_get", json!({"id": note["id"]}));

    assert_eq!(got["now"]["code"], "    items.sum(&:price)\n", "{got}");
}

#[test]
fn mcp_posts_one_push_for_a_note_added_in_its_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut bridge = Bridge::start(dir.path(), &shop.join("lib"));

    add_cart_note(dir.path(), &other);
    bridge.no_notification();
    let note = add_cart_note(dir.path(), &shop);

    let notification = bridge.notification();
    let params = &notification["params"];
    assert_eq!(
        params["meta"],
        json!({"id": note["id"], "path": "lib/cart.rb", "start": "3", "end": "3"})
    );
    let content = params["content"].as_str().unwrap();
    for part in [
        "lib/cart.rb:3-3",
        "    items.sum(&:price)",
        "Discount is lost.",
    ] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();

    // Changes are read through the tools, not pushed.
    let id = note["id"].as_str().unwrap();
    loomd_call(
        dir.path(),
        "note.set_status",
        json!({"id": id, "status": "addressed"}),
    );
    bridge.no_notification();
}

#[test]
fn mcp_gives_each_push_an_id_of_its_own_in_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = started_plan(dir.path(), "cart-fix", json!([{"title": "Code"}]));
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let [first, second] = ["high", "low"].map(|priority| {
        let change = json!({"id": ids[0], "priority": priority});
        loomd_call(dir.path(), "task.set", change);
        bridge.notification()["params"].clone()
    });

    let [(said, id), (said_again, other_id)] = [&first, &second].map(said_and_id);
    assert_eq!(said, said_again);
    assert_eq!(first["meta"], second["meta"]);
    assert_ne!(id, other_id);
}

#[test]
fn mcp_merges_three_changes_made_at_once_into_one_push() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let steps = json!([{"title": "Contract"}, {"title": "Code"}, {"title": "Docs"}]);
    let ids = started_plan(dir.path(), "cart-fix", steps);
    let mut bridge = Bridge::start_at_pace(dir.path(), &shop, None);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let started = Instant::now();
    for id in &ids {
        let change = json!({"id": id, "priority": "high"});
        loomd_call(dir.path(), "task.set", change);
    }
    assert!(started.elapsed() < Duration::from_millis(100));
    let params = bridge.notification()["params"].clone();

    assert_eq!(params["meta"], json!({"kind": "batch", "count": "3"}));
    let parts = parts(&params);
    assert_eq!(parts.len(), 3, "{params}");
    for ((part, id), title) in parts.iter().zip(&ids).zip(["Contract", "Code", "Docs"]) {
        assert_eq!(
            part["meta"],
            json!({"kind": "task", "event": "changed", "id": id, "plan": "cart-fix",
                   "status": "open", "changed": "priority"})
        );
        assert!(part["content"].as_str().unwrap().contains(title), "{part}");
    }
}

#[test]
fn mcp_sends_at_a_bounded_rate_while_changes_keep_coming_and_loses_none() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let interval = Duration::from_millis(300);
    let mut bridge = Bridge::start_at_pace(dir.path(), &shop, Some("50,300"));

    let started = Instant::now();
    let mut added = Vec::new();
    while started.elapsed() < 3 * interval {
        added.push(add_cart_note(dir.path(), &shop)["id"].clone());
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut heard = Vec::new();
    let mut sent = 0;
    while heard.len() < added.len() {
        let pushed = parts(&bridge.notification()["params"]);
        heard.extend(pushed.iter().map(|push| push["meta"]["id"].clone()));
        sent += 1;
    }

    assert_eq!(heard, added);
    let most = started.elapsed().as_millis() / interval.as_millis() + 1;
    assert!(sent <= most, "{sent} pushes in {:?}", started.elapsed());
    assert!(sent > 1, "held until the changes stopped");
}

/// A pace whose posts wait at most 300 ms for the inbox.
const IMPATIENT: &str = "50,100,300";

/// A bridge in `shop`, at [`IMPATIENT`], whose inbox is at `path`, where nothing listens yet.
fn start_without_inbox(dir: &Path, shop: &Path, path: &Path) -> Bridge {
    let vars = [
        ("LOOM_TEST_PUSH_PACE", IMPATIENT),
        ("LOOM_LABELS", "colour=green"),
        (INBOX, path.to_str().unwrap()),
    ];
    let mut bridge = Bridge::spawn_with(dir, shop, &vars);
    bridge.initialize("2025-06-18");
    bridge
}

/// Accepts connections at `path` for as long as the test runs, and never reads from them. Each one
/// accepted is sent on.
fn listen_without_reading(path: &Path) -> mpsc::Receiver<UnixStream> {
    let listener = UnixListener::bind(path).unwrap();
    let (tx, accepted) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if tx.send(stream.unwrap()).is_err() {
                return;
            }
        }
    });
    accepted
}

#[test]
fn mcp_keeps_pushes_in_order_while_the_inbox_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let path = dir.path().join("late.sock");
    let mut bridge = start_without_inbox(dir.path(), &shop, &path);

    let added: Vec<Value> = (0..3)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            add_cart_note(dir.path(), &shop)["id"].clone()
        })
        .collect();
    bridge.inbox = Inbox::listen(&path);
    let heard = bridge.pushes(3);

    let heard: Vec<Value> = heard
        .iter()
        .map(|push| push["meta"]["id"].clone())
        .collect();
    assert_eq!(heard, added);
    bridge.no_notification();
}

#[test]
fn mcp_posts_a_push_again_unchanged_when_the_inbox_goes_away_without_reading_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let path = dir.path().join("late.sock");
    let accepted = listen_without_reading(&path);
    let mut bridge = start_without_inbox(dir.path(), &shop, &path);

    let first = add_cart_note(dir.path(), &shop);
    let mut unread = accepted.recv_timeout(WAIT).unwrap();
    let second = add_cart_note(dir.path(), &shop);
    std::fs::remove_file(&path).unwrap();
    bridge.inbox = Inbox::listen(&path);
    let mut line = String::new();
    unread.read_to_string(&mut line).unwrap();
    let again = bridge.notification()["params"].clone();
    let next = bridge.notification()["params"].clone();

    assert_eq!(again, push(&line));
    assert_eq!(again["meta"]["id"], first["id"]);
    assert_eq!(next["meta"]["id"], second["id"]);
}

#[test]
fn mcp_answers_tools_and_ends_while_a_post_is_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let path = dir.path().join("stuck.sock");
    let accepted = listen_without_reading(&path);
    let vars = [
        ("LOOM_TEST_PUSH_PACE", PACE),
        (INBOX, path.to_str().unwrap()),
    ];
    let mut bridge = Bridge::spawn_with(dir.path(), &shop, &vars);
    bridge.initialize("2025-06-18");

    add_cart_note(dir.path(), &shop);
    let _unread = accepted.recv_timeout(WAIT).unwrap();
    let started = Instant::now();
    let listed = bridge.ok("notes_list", json!({}));
    bridge.close();

    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn mcp_reports_a_message_pushed_only_once_the_inbox_took_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let path = dir.path().join("late.sock");
    let accepted = listen_without_reading(&path);
    let mut bridge = start_without_inbox(dir.path(), &shop, &path);
    bridge.ok("labels_list", json!({}));
    let send = json!({"to": ["colour=green"], "body": "Hello.", "by": "somebody"});
    let id = loomd_call(dir.path(), "message.send", send)["id"].clone();
    let pushed = || {
        let message = loomd_call(dir.path(), "message.get", json!({"id": id}));
        message["receivers"][0]["pushed"].clone()
    };

    let _unread = accepted.recv_timeout(WAIT).unwrap();
    std::thread::sleep(QUIET);
    let before = pushed();
    std::fs::remove_file(&path).unwrap();
    bridge.inbox = Inbox::listen(&path);
    bridge.notification();
    std::thread::sleep(QUIET);

    assert_eq!(before, Value::Null);
    assert!(pushed().is_string());
}

#[test]
fn mcp_tells_a_gap_on_a_tool_result_while_the_inbox_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let path = dir.path().join("late.sock");
    let mut bridge = start_without_inbox(dir.path(), &shop, &path);
    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    wait_for_holders(dir.path(), &["colour=green"], 1);
    add_cart_note(dir.path(), &shop);
    std::thread::sleep(QUIET);

    let told = blocks(&mut bridge, "notes_list");
    bridge.inbox = Inbox::listen(&path);
    let push = bridge.notification()["params"].clone();

    assert!(told[1].contains(MISSED), "{told:?}");
    let content = push["content"].as_str().unwrap();
    assert!(!content.contains(MISSED), "{content}");
}

const NO_PUSHES: &str = "Loom cannot push to this session";

#[test]
fn mcp_without_an_inbox_says_so_once_and_leaves_messages_unpushed() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let vars = [("LOOM_LABELS", "colour=green"), (INBOX, "")];
    let mut bridge = Bridge::spawn_with(dir.path(), &shop, &vars);
    bridge.initialize("2025-06-18");
    let send = json!({"to": ["colour=green"], "body": "Hello.", "by": "somebody"});
    let id = loomd_call(dir.path(), "message.send", send)["id"].clone();
    std::thread::sleep(QUIET);

    let checked = blocks(&mut bridge, "plan_goal_check");
    let first = blocks(&mut bridge, "notes_list");
    let second = blocks(&mut bridge, "notes_list");

    assert_eq!(checked.len(), 1, "{checked:?}");
    assert!(first[1].contains(NO_PUSHES), "{first:?}");
    assert!(first[1].contains("messages_list"), "{first:?}");
    assert_eq!(second.len(), 1, "{second:?}");
    let message = loomd_call(dir.path(), "message.get", json!({"id": id}));
    assert_eq!(message["receivers"][0]["pushed"], Value::Null);
}

#[test]
fn mcp_tells_a_session_that_its_inbox_stopped_answering_and_that_it_answers_again() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let path = dir.path().join("late.sock");
    let mut bridge = start_without_inbox(dir.path(), &shop, &path);

    add_cart_note(dir.path(), &shop);
    let at_once = blocks(&mut bridge, "notes_list");
    let deadline = Instant::now() + WAIT;
    let later = loop {
        assert!(Instant::now() < deadline, "never told");
        let told = blocks(&mut bridge, "notes_list");
        if told.len() > 1 {
            break told;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let again = blocks(&mut bridge, "notes_list");
    bridge.inbox = Inbox::listen(&path);
    let back = bridge.notification()["params"].clone();
    add_cart_note(dir.path(), &shop);
    let next = bridge.notification()["params"].clone();

    assert_eq!(at_once.len(), 1, "{at_once:?}");
    assert!(later[1].contains(NO_PUSHES), "{later:?}");
    assert_eq!(again.len(), 1, "{again:?}");
    let says_so = |push: &Value| push["content"].as_str().unwrap().contains(PUSHES_AGAIN);
    assert!(says_so(&back), "{back}");
    assert!(!says_so(&next), "{next}");
}

const PUSHES_AGAIN: &str = "Loom's pushes reach this session again";

/// Forty pushes, each a note in `shop`, taken by a session that ends no turn.
fn forty_unread(dir: &Path, bridge: &mut Bridge, shop: &Path) {
    for _ in 0..40 {
        add_cart_note(dir, shop);
        bridge.notification();
    }
}

/// A bridge in `shop` that posts fast, and lets a held push through after `let_through`
/// milliseconds.
fn start_fast(dir: &Path, shop: &Path, let_through: u32) -> Bridge {
    let pace = format!("1,1,5000,{let_through}");
    let vars = [
        ("LOOM_TEST_PUSH_PACE", &*pace),
        ("LOOM_LABELS", "colour=green"),
    ];
    let mut bridge = Bridge::spawn_with(dir, shop, &vars);
    bridge.initialize("2025-06-18");
    bridge
}

#[test]
fn mcp_holds_pushes_after_forty_until_a_turn_ends() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = start_fast(dir.path(), &shop, 60_000);
    forty_unread(dir.path(), &mut bridge, &shop);

    let send = json!({"to": ["colour=green"], "body": "Hello.", "by": "somebody"});
    let message = loomd_call(dir.path(), "message.send", send)["id"].clone();
    let note = add_cart_note(dir.path(), &shop)["id"].clone();
    bridge.ok("notes_list", json!({}));
    bridge.no_notification();
    let held = loomd_call(dir.path(), "message.get", json!({"id": message}));
    bridge.ok("plan_goal_check", json!({}));
    let released = bridge.notification()["params"].clone();

    assert_eq!(held["receivers"][0]["pushed"], Value::Null);
    let parts = parts(&released);
    let ids: Vec<&Value> = parts.iter().map(|part| &part["meta"]["id"]).collect();
    assert_eq!(ids, [&message, &note]);
}

#[test]
fn mcp_tells_a_session_that_never_ends_a_turn_that_pushes_have_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = start_fast(dir.path(), &shop, 1);
    forty_unread(dir.path(), &mut bridge, &shop);
    let before = blocks(&mut bridge, "notes_list");

    for _ in 0..8 {
        add_cart_note(dir.path(), &shop);
        bridge.notification();
    }
    add_cart_note(dir.path(), &shop);
    bridge.no_notification();
    let after = blocks(&mut bridge, "notes_list");
    bridge.ok("plan_goal_check", json!({}));
    let released = bridge.notification()["params"]["content"].clone();

    assert_eq!(before.len(), 1, "{before:?}");
    assert!(after[1].contains(NO_PUSHES), "{after:?}");
    assert!(released.as_str().unwrap().contains(PUSHES_AGAIN));
}

#[test]
fn mcp_says_nothing_of_a_hold_that_the_end_of_a_turn_lifted() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = start_fast(dir.path(), &shop, 1);
    forty_unread(dir.path(), &mut bridge, &shop);
    for _ in 0..8 {
        add_cart_note(dir.path(), &shop);
        bridge.notification();
    }

    bridge.ok("plan_goal_check", json!({}));
    std::thread::sleep(QUIET);
    let after = blocks(&mut bridge, "notes_list");

    assert_eq!(after[1..], [] as [&str; 0]);
}

#[test]
fn mcp_posts_a_push_longer_than_a_merged_one_may_be_whole() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let body = format!("{}\n", "long ".repeat(60_000));
    let anchor = json!({"type": "range", "path": "lib/cart.rb", "start": 3, "end": 3,
                        "snippet": "    items.sum(&:price)\n"});

    let note = json!({"worktree": shop, "anchor": anchor, "body": body});
    loomd_call(dir.path(), "note.add", note);

    let content = bridge.notification()["params"]["content"].clone();
    assert!(content.as_str().unwrap().contains(&body));
}

/// The pushes a notification holds, each as its `content` and `meta`.
fn parts(params: &Value) -> Vec<Value> {
    if params["meta"]["kind"] != "batch" {
        return vec![params.clone()];
    }
    let (said, id) = said_and_id(params);
    said.split(&format!("--- {id} "))
        .skip(1)
        .map(|part| {
            let (header, content) = part.split_once('\n').unwrap();
            let (_, meta) = header.split_once(' ').unwrap();
            let meta: Value = serde_json::from_str(meta).unwrap();
            json!({"content": content, "meta": meta})
        })
        .collect()
}

/// What a push says, and the id its last line carries beside its attributes.
fn said_and_id(params: &Value) -> (String, String) {
    let content = params["content"].as_str().unwrap();
    let (said, ending) = content
        .rsplit_once("\n(loom push ")
        .unwrap_or_else(|| panic!("no id at the end of {content}"));
    let (id, attributes) = ending.trim_end().split_once(") ").unwrap();
    let attributes: Value = serde_json::from_str(attributes).unwrap();
    assert_eq!(attributes, params["meta"], "{content}");
    (said.to_owned(), id.to_owned())
}

#[test]
fn mcp_starts_without_loomd_and_reconnects_once_it_is_up() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    let error = bridge.tool("notes_list", json!({})).unwrap_err();
    let socket = dir.path().join("loomd.sock");
    assert!(error.contains(socket.to_str().unwrap()), "{error}");

    let _daemon = Daemon::start(dir.path());
    assert_eq!(bridge.ok("notes_list", json!({})), json!([]));
    let note = add_cart_note(dir.path(), &shop);
    let notification = bridge.notification();
    assert_eq!(notification["params"]["meta"]["id"], note["id"]);
}

/// Starts loomd again under an idle `bridge` in `shop`, and returns once the bridge hears it, with
/// the first push it sent. Notes in `shop` are the probe, so no tool is called.
fn restart(dir: &Path, bridge: &mut Bridge, shop: &Path) -> (Daemon, Value) {
    let daemon = Daemon::start(dir);
    let deadline = Instant::now() + WAIT;
    let first = loop {
        assert!(Instant::now() < deadline, "the bridge never reconnected");
        add_cart_note(dir, shop);
        if let Ok(push) = bridge.inbox.pushes.recv_timeout(Duration::from_millis(50)) {
            break push;
        }
    };
    while bridge.inbox.pushes.recv_timeout(QUIET).is_ok() {}
    (daemon, first)
}

/// The text blocks of the result of a tool called without arguments.
fn blocks(bridge: &mut Bridge, name: &str) -> Vec<String> {
    blocks_of(bridge, name, json!({}))
}

/// The text blocks of a tool's result: its JSON, then what the session is told beside it.
fn blocks_of(bridge: &mut Bridge, name: &str, arguments: Value) -> Vec<String> {
    let response = bridge.request("tools/call", json!({"name": name, "arguments": arguments}));
    let content = response["result"]["content"].as_array().unwrap();
    let text = |block: &Value| block["text"].as_str().unwrap().to_owned();
    content.iter().map(text).collect()
}

const MISSED: &str = "may have been missed";

#[test]
fn mcp_idle_bridge_reconnects_by_itself_and_pushes_what_it_follows() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = started_plan(dir.path(), "cart-fix", json!([{"title": "Code"}]));
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    drop(daemon);
    let (_daemon, _) = restart(dir.path(), &mut bridge, &shop);
    let change = json!({"id": ids[0], "priority": "high"});
    loomd_call(dir.path(), "task.set", change);

    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], ids[0], "{params}");
    assert_eq!(params["meta"]["changed"], "priority", "{params}");
}

#[test]
fn mcp_started_without_loomd_connects_by_itself_once_it_is_up() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    let (_daemon, first) = restart(dir.path(), &mut bridge, &shop);

    let content = first["content"].as_str().unwrap();
    assert!(content.contains("Review note"), "{content}");
    assert!(content.contains(MISSED), "{content}");
}

#[test]
fn mcp_tells_of_a_lost_connection_on_the_next_push_and_then_on_no_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    drop(daemon);
    let (_daemon, first) = restart(dir.path(), &mut bridge, &shop);
    let result = blocks(&mut bridge, "tasks_list");
    add_cart_note(dir.path(), &shop);
    let second = bridge.notification()["params"].clone();

    let content = first["content"].as_str().unwrap();
    assert_eq!(content.matches(MISSED).count(), 1, "{content}");
    assert_eq!(result, ["[]"]);
    let content = second["content"].as_str().unwrap();
    assert!(!content.contains(MISSED), "{content}");
}

#[test]
fn mcp_tells_of_a_lost_connection_on_the_next_tool_result_and_then_on_no_push() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    // The Stop hook reads this one, not the session.
    let hook = blocks(&mut bridge, "plan_goal_check");
    let told = blocks(&mut bridge, "tasks_list");
    let after = blocks(&mut bridge, "tasks_list");
    add_cart_note(dir.path(), &shop);
    let push = bridge.notification()["params"].clone();

    assert_eq!(hook, ["{}"]);
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[0], "[]");
    assert!(told[1].contains(MISSED), "{told:?}");
    assert_eq!(after, ["[]"]);
    let content = push["content"].as_str().unwrap();
    assert!(!content.contains(MISSED), "{content}");
}

#[test]
fn mcp_tells_of_a_lost_connection_after_a_tool_call_the_client_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let wait = bridge.send_request(
        "tools/call",
        json!({"name": "tasks_wait", "arguments": {"timeout_s": 2}}),
    );
    bridge.no_notification();
    bridge.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                       "params": {"requestId": wait}}),
    );

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    // The cancelled wait goes on to its own end.
    std::thread::sleep(Duration::from_millis(2500));
    let told = blocks(&mut bridge, "tasks_list");

    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains(MISSED), "{told:?}");
}

/// Waits until every thread of `pid` has stopped, which is some time after the signal is sent.
fn wait_until_stopped(pid: u32) {
    let deadline = Instant::now() + WAIT;
    let is_stopped = |task: std::fs::DirEntry| {
        let stat = std::fs::read_to_string(task.path().join("stat")).unwrap();
        // The state follows the name, which is in parentheses.
        stat.rsplit_once(") ").unwrap().1.starts_with('T')
    };
    let tasks = || std::fs::read_dir(format!("/proc/{pid}/task")).unwrap();
    while !tasks().all(|task| is_stopped(task.unwrap())) {
        assert!(Instant::now() < deadline, "{pid} did not stop");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// How long a bridge goes on trying to take labels another session holds, and some more.
const REFUSED: Duration = Duration::from_millis(5500);

/// Who holds all of `labels`.
fn holders(dir: &Path, labels: &[&str]) -> Vec<String> {
    let listed = loomd_call(dir, "labels.list", json!({"labels": labels}));
    let by = |holder: &Value| holder["by"].as_str().unwrap().to_owned();
    listed.as_array().unwrap().iter().map(by).collect()
}

/// Waits until `count` sessions hold all of `labels`, and returns them.
fn wait_for_holders(dir: &Path, labels: &[&str], count: usize) -> Vec<String> {
    let deadline = Instant::now() + WAIT;
    loop {
        let holders = holders(dir, labels);
        if holders.len() == count {
            return holders;
        }
        assert!(Instant::now() < deadline, "{holders:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A connection holding `labels` exclusively as `by`, for as long as the stream is kept.
fn hold_exclusively(dir: &Path, by: &str, labels: &[&str]) -> UnixStream {
    let mut stream = UnixStream::connect(dir.join("loomd.sock")).unwrap();
    let params = json!({"labels": labels, "exclusive": true, "by": by});
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "labels.take", "params": params});
    stream.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).unwrap();
    assert!(answer.contains("since"), "{answer}");
    stream
}

const NO_LABELS: &str = "holds no loom labels";

#[test]
fn mcp_holds_the_labels_in_its_variable_and_takes_them_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, " fruit=pear\n\tcolour=green ");

    let first = loomd_call(dir.path(), "labels.list", json!({}));
    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    let again = wait_for_holders(dir.path(), &["colour=green", "fruit=pear"], 1);
    let told = blocks(&mut bridge, "tasks_list");

    assert_eq!(first[0]["labels"], json!(["colour=green", "fruit=pear"]));
    assert_eq!(first[0]["exclusive"], false);
    let by = first[0]["by"].as_str().unwrap();
    assert!(by.starts_with("claude-"), "{by}");
    assert!(by.ends_with(&format!("@{}", shop.display())), "{by}");
    assert_eq!(again, [by]);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(!told[1].contains("labels"), "{told:?}");
}

#[test]
fn mcp_without_labels_in_its_variable_holds_none_and_says_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut unset = Bridge::start(dir.path(), &shop);
    let mut blank = Bridge::start_labelled(dir.path(), &shop, " \n");

    let holding = holders(dir.path(), &[]);
    let told = [&mut unset, &mut blank].map(|bridge| blocks(bridge, "tasks_list"));

    assert!(holding.is_empty(), "{holding:?}");
    assert_eq!(told, [["[]"], ["[]"]]);
}

#[test]
fn mcp_sessions_share_a_set_and_one_killed_frees_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let crashing = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let _staying = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let both = holders(dir.path(), &["colour=green"]);
    crashing.crash();
    let left = wait_for_holders(dir.path(), &["colour=green"], 1);

    assert_eq!(both.len(), 2);
    assert_eq!(left, both[1..]);
}

#[test]
fn mcp_tells_of_refused_labels_once_on_the_next_push_and_works_as_usual() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let _holder = Bridge::start_labelled(dir.path(), &shop, "colour=green exclusive");
    let mut refused = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let trying = blocks(&mut refused, "tasks_list");
    std::thread::sleep(REFUSED);
    refused.no_notification();
    add_cart_note(dir.path(), &shop);
    let push = refused.notification()["params"].clone();
    let after = blocks(&mut refused, "tasks_list");

    let holding = holders(dir.path(), &[]);
    assert_eq!(holding.len(), 1, "{holding:?}");
    assert_eq!(trying, ["[]"]);
    let content = push["content"].as_str().unwrap();
    assert!(content.contains("Review note"), "{content}");
    assert!(content.contains(NO_LABELS), "{content}");
    let reason = format!("{} holds colour=green exclusively", holding[0]);
    assert!(content.contains(&reason), "{content}");
    assert_eq!(after, ["[]"]);
}

#[test]
fn mcp_started_as_its_old_process_ends_is_not_refused_by_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let old = Bridge::start_labelled(dir.path(), &shop, "exclusive colour=green");
    let old_name = holders(dir.path(), &[]);

    let mut new = Bridge::start_labelled(dir.path(), &shop, "exclusive colour=green");
    std::thread::sleep(Duration::from_secs(1));
    old.crash();
    let deadline = Instant::now() + WAIT;
    while holders(dir.path(), &["colour=green"]) == old_name || holders(dir.path(), &[]).is_empty()
    {
        assert!(Instant::now() < deadline, "the new process holds nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
    let told = blocks(&mut new, "tasks_list");

    assert_eq!(told, ["[]"]);
}

#[test]
fn mcp_tells_of_refused_labels_beside_a_lost_connection_and_then_of_getting_them_back() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    bridge.signal("STOP");
    drop(daemon);
    let daemon = Daemon::start(dir.path());
    let holder = hold_exclusively(dir.path(), "other", &["colour=green"]);
    bridge.signal("CONT");
    std::thread::sleep(REFUSED);
    let refused = blocks(&mut bridge, "tasks_list");
    drop(holder);
    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    wait_for_holders(dir.path(), &["colour=green"], 1);
    let held = blocks(&mut bridge, "tasks_list");
    let after = blocks(&mut bridge, "tasks_list");

    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(
        refused[1].contains("Loom could not reach loomd"),
        "{refused:?}"
    );
    assert!(refused[1].contains(NO_LABELS), "{refused:?}");
    assert!(
        refused[1].contains("other holds colour=green exclusively"),
        "{refused:?}"
    );
    assert_eq!(held.len(), 2, "{held:?}");
    assert!(
        held[1].contains("now holds its loom labels: colour=green"),
        "{held:?}"
    );
    assert_eq!(after, ["[]"]);
}

#[test]
fn mcp_tells_of_a_malformed_variable_and_works_as_usual() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");

    for malformed in ["colour", "exclusive"] {
        let mut bridge = Bridge::start_labelled(dir.path(), &shop, malformed);
        let told = blocks(&mut bridge, "tasks_list");
        let after = blocks(&mut bridge, "tasks_list");

        assert_eq!(told.len(), 2, "{malformed}: {told:?}");
        assert_eq!(told[0], "[]");
        assert!(told[1].contains(NO_LABELS), "{malformed}: {told:?}");
        assert!(told[1].contains("LOOM_LABELS"), "{malformed}: {told:?}");
        assert_eq!(after, ["[]"]);
    }
    assert!(holders(dir.path(), &[]).is_empty());
}

/// Answers on `dir`'s socket as a loomd from before labels does.
fn old_loomd(dir: &Path) {
    fake_loomd(dir, |method| match method {
        "subscribe" => Ok(Value::Null),
        "task.list" => Ok(json!([])),
        method => Err((-32601, format!("no method {method}"))),
    });
}

/// Answers the first connection on `dir`'s socket with what `result` gives for each method.
fn fake_loomd(dir: &Path, result: fn(&str) -> Result<Value, (i64, String)>) {
    let listener = UnixListener::bind(dir.join("loomd.sock")).unwrap();
    let answer = move |line: String| {
        let request: Value = serde_json::from_str(&line).unwrap();
        let mut response = json!({"jsonrpc": "2.0", "id": request["id"]});
        match result(request["method"].as_str().unwrap()) {
            Ok(result) => response["result"] = result,
            Err((code, message)) => {
                response["error"] = json!({"code": code, "message": message});
            }
        }
        format!("{response}\n")
    };
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        for line in BufReader::new(stream.try_clone().unwrap()).lines() {
            stream.write_all(answer(line.unwrap()).as_bytes()).unwrap();
        }
    });
}

#[test]
fn mcp_tells_that_a_loomd_without_labels_holds_none_and_works_as_usual() {
    let dir = tempfile::tempdir().unwrap();
    old_loomd(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let told = blocks(&mut bridge, "tasks_list");
    let after = blocks(&mut bridge, "tasks_list");

    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[0], "[]");
    assert!(told[1].contains(NO_LABELS), "{told:?}");
    assert!(told[1].contains("no method labels.take"), "{told:?}");
    assert_eq!(after, ["[]"]);
}

#[test]
fn mcp_takes_lists_and_releases_labels_through_its_tools() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let taken = bridge.ok(
        "labels_take",
        json!({"labels": ["colour=red", "fruit=pear"], "exclusive": true}),
    );
    let red = bridge.ok("labels_list", json!({"labels": ["colour=red"]}));
    let green = bridge.ok("labels_list", json!({"labels": ["colour=green"]}));
    let released = bridge.ok("labels_release", json!({}));
    let all = bridge.ok("labels_list", json!({}));

    assert_eq!(taken["labels"], json!(["colour=red", "fruit=pear"]));
    assert_eq!(taken["exclusive"], true);
    assert_eq!(red, json!([taken]));
    assert_eq!(green, json!([]));
    assert_eq!(released, Value::Null);
    assert_eq!(all, json!([]));
}

#[test]
fn mcp_refused_labels_take_names_the_holder_frees_the_old_set_and_is_not_told_again() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let _holder = hold_exclusively(dir.path(), "other", &["colour=red"]);

    let started = Instant::now();
    let refused = bridge.tool("labels_take", json!({"labels": ["colour=red"]}));
    let answered_in = started.elapsed();
    let after = blocks(&mut bridge, "tasks_list");

    let error = refused.unwrap_err();
    assert!(
        error.contains("other holds colour=red exclusively"),
        "{error}"
    );
    assert!(error.contains(NO_LABELS), "{error}");
    assert!(error.contains("held before"), "{error}");
    assert!(answered_in < Duration::from_secs(1), "{answered_in:?}");
    assert_eq!(after, ["[]"]);
    assert_eq!(holders(dir.path(), &[]), ["other"]);
}

/// Calls a tool and cancels it while loomd is suspended, so that it is cancelled before it has an
/// answer, and returns once it has ended anyway.
fn cancelled(bridge: &mut Bridge, daemon: &Daemon, name: &str, arguments: Value) {
    let loomd = |signal: &str| {
        let pid = daemon.child.id().to_string();
        let sent = Command::new("kill").args(["-s", signal, &pid]).status();
        assert!(sent.unwrap().success(), "kill -s {signal} {pid}");
    };
    loomd("STOP");
    wait_until_stopped(daemon.child.id());
    let id = bridge.send_request("tools/call", json!({"name": name, "arguments": arguments}));
    bridge.no_notification();
    bridge.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                       "params": {"requestId": id}}),
    );
    bridge.no_notification();
    loomd("CONT");
    bridge.no_notification();
}

#[test]
fn mcp_tells_of_labels_refused_to_a_take_the_client_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let _holder = hold_exclusively(dir.path(), "other", &["colour=red"]);

    let take = json!({"labels": ["colour=red"]});
    cancelled(&mut bridge, &daemon, "labels_take", take);
    let told = blocks(&mut bridge, "tasks_list");
    let after = blocks(&mut bridge, "tasks_list");

    assert_eq!(holders(dir.path(), &[]), ["other"]);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains(NO_LABELS), "{told:?}");
    assert!(
        told[1].contains("other holds colour=red exclusively"),
        "{told:?}"
    );
    assert_eq!(after, ["[]"]);
}

#[test]
fn mcp_tells_of_labels_a_cancelled_take_or_release_changed() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let take = json!({"labels": ["colour=red"]});
    cancelled(&mut bridge, &daemon, "labels_take", take);
    let red = holders(dir.path(), &["colour=red"]);
    let taken = blocks(&mut bridge, "tasks_list");
    cancelled(&mut bridge, &daemon, "labels_release", json!({}));
    let none = holders(dir.path(), &[]);
    let released = blocks(&mut bridge, "tasks_list");
    let after = blocks(&mut bridge, "tasks_list");

    assert_eq!(red.len(), 1);
    assert_eq!(taken.len(), 2, "{taken:?}");
    assert!(
        taken[1].contains("now holds its loom labels: colour=red"),
        "{taken:?}"
    );
    assert!(none.is_empty(), "{none:?}");
    assert_eq!(released.len(), 2, "{released:?}");
    assert!(
        released[1].contains("released its loom labels"),
        "{released:?}"
    );
    assert_eq!(after, ["[]"]);
}

#[test]
fn mcp_keeps_untold_labels_through_a_cancelled_call_that_changes_none() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour");

    cancelled(&mut bridge, &daemon, "labels_list", json!({}));
    let told = blocks(&mut bridge, "tasks_list");

    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains(NO_LABELS), "{told:?}");
}

#[test]
fn mcp_malformed_labels_take_changes_nothing_and_an_empty_one_points_to_release() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let empty = bridge.tool("labels_take", json!({"labels": []}));
    let malformed = bridge.tool("labels_take", json!({"labels": ["colour"]}));

    assert!(empty.unwrap_err().contains("release"));
    assert!(malformed.unwrap_err().contains("key=value"));
    assert_eq!(holders(dir.path(), &["colour=green"]).len(), 1);
}

#[test]
fn mcp_takes_again_after_a_restart_what_its_tools_last_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut taking = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut releasing = Bridge::start_labelled(dir.path(), &shop, "colour=blue");
    taking.ok("labels_take", json!({"labels": ["colour=red"]}));
    releasing.ok("labels_release", json!({}));

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    // Each answers only once it has connected again, and by then has taken what it takes.
    taking.ok("tasks_list", json!({}));
    releasing.ok("tasks_list", json!({}));

    let red = holders(dir.path(), &["colour=red"]);
    assert_eq!(red.len(), 1);
    assert_eq!(holders(dir.path(), &[]), red);
}

#[test]
fn mcp_labels_tools_end_a_take_still_being_tried() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let holder = hold_exclusively(dir.path(), "other", &["colour=green"]);
    let mut taking = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut releasing = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    taking.ok("labels_take", json!({"labels": ["colour=red"]}));
    releasing.ok("labels_release", json!({}));
    drop(holder);
    std::thread::sleep(REFUSED);
    let told = [&mut taking, &mut releasing].map(|bridge| blocks(bridge, "tasks_list"));

    let red = holders(dir.path(), &["colour=red"]);
    assert_eq!(red.len(), 1);
    assert_eq!(holders(dir.path(), &[]), red);
    assert_eq!(told, [["[]"], ["[]"]]);
}

#[test]
fn mcp_labels_tools_without_loomd_decide_what_the_next_connection_takes() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    let mut taking = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut releasing = Bridge::start_labelled(dir.path(), &shop, "colour=blue");

    let unreachable = taking.tool("labels_take", json!({"labels": ["colour=red"]}));
    let released = releasing.ok("labels_release", json!({}));
    let _daemon = Daemon::start(dir.path());
    let told = blocks(&mut taking, "tasks_list");
    releasing.ok("tasks_list", json!({}));

    let error = unreachable.unwrap_err();
    assert!(error.contains("loomd.sock"), "{error}");
    assert!(error.contains("once loom reaches loomd"), "{error}");
    assert_eq!(released, Value::Null);
    let red = holders(dir.path(), &["colour=red"]);
    assert_eq!(red.len(), 1);
    assert_eq!(holders(dir.path(), &[]), red);
    assert!(
        told[1].contains("now holds its loom labels: colour=red"),
        "{told:?}"
    );
}

/// Suspends `bridge` while `change` happens, and wakes it once loomd is killed right after that.
fn change_unhandled(dir: &Path, bridge: &mut Bridge, daemon: Daemon, change: Value) {
    bridge.signal("STOP");
    loomd_call(dir, "task.set", change);
    drop(daemon);
    bridge.signal("CONT");
}

#[test]
fn mcp_pushes_a_task_whole_that_was_triaged_just_before_loomd_went() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let task = task_add(
        dir.path(),
        json!({"title": "Slow", "body": "Since Monday.\n", "category": "ci"}),
    );
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"category": "bug"}));

    let triage = json!({"id": task["id"], "category": "bug"});
    change_unhandled(dir.path(), &mut bridge, daemon, triage);
    let pushes = bridge.pushes(1);

    assert_eq!(pushes[0]["meta"]["id"], task["id"]);
    let content = pushes[0]["content"].as_str().unwrap();
    for part in ["triaged into category bug", "Slow", "Since Monday."] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
}

#[test]
fn mcp_pushes_a_step_with_its_title_that_changed_just_before_loomd_went() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = started_plan(dir.path(), "cart-fix", json!([{"title": "Code"}]));
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let change = json!({"id": ids[0], "priority": "high"});
    change_unhandled(dir.path(), &mut bridge, daemon, change);
    let pushes = bridge.pushes(1);

    assert_eq!(pushes[0]["meta"]["id"], ids[0]);
    let content = pushes[0]["content"].as_str().unwrap();
    assert!(content.contains("\"Code\""), "{content}");
}

#[test]
fn mcp_pushes_a_note_at_a_steps_worktree_that_came_just_before_loomd_went() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let steps = json!([{"title": "Code", "worktree": other}]);
    let ids = started_plan(dir.path(), "cart-fix", steps);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    bridge.signal("STOP");
    let note = add_cart_note(dir.path(), &other);
    drop(daemon);
    bridge.signal("CONT");
    let push = bridge.notification()["params"].clone();

    assert_eq!(push["meta"]["id"], note["id"], "{push}");
    assert_eq!(push["meta"]["step"], ids[0], "{push}");
}

#[test]
fn mcp_refuses_a_handshake_free_request_and_names_the_versions_it_supports() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::spawn(dir.path(), &shop);

    let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                      "io.modelcontextprotocol/clientCapabilities": {}});
    let refused = bridge.request("tools/list", json!({"_meta": meta}));

    assert_eq!(refused["error"]["code"], -32022, "{refused}");
    assert_eq!(
        refused["error"]["data"]["supported"],
        json!(["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"]),
        "{refused}"
    );
    // The client can fall back to the handshake on the same connection.
    assert_eq!(
        bridge.initialize("2025-11-25")["protocolVersion"],
        "2025-11-25"
    );
    let note = add_cart_note(dir.path(), &shop);
    assert_eq!(bridge.notification()["params"]["meta"]["id"], note["id"]);
}

#[test]
fn mcp_negotiates_the_newest_handshake_version_and_still_pushes() {
    for requested in ["2026-07-28", "2025-11-25"] {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = Daemon::start(dir.path());
        let shop = repo(dir.path(), "shop");
        let mut bridge = Bridge::spawn(dir.path(), &shop);

        let init = bridge.initialize(requested);

        assert_eq!(init["protocolVersion"], "2025-11-25", "{requested}: {init}");
        let note = add_cart_note(dir.path(), &shop);
        let notification = bridge.notification();
        assert_eq!(notification["params"]["meta"]["id"], note["id"]);
    }
}

/// The vault directory a note's file is in, which is how the vault names its repo.
fn slug(note: &Value) -> String {
    let file = Path::new(note["file"].as_str().unwrap());
    let dir = file.parent().unwrap().file_name().unwrap();
    dir.to_str().unwrap().to_owned()
}

#[test]
fn mcp_lists_every_worktrees_notes_with_all() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mine = add_cart_note(dir.path(), &shop);
    let theirs = add_cart_note(dir.path(), &other);
    let mut bridge = Bridge::start(dir.path(), &shop);

    let listed = bridge.ok("notes_list", json!({"all": true}));

    let entries = listed.as_array().unwrap();
    assert_eq!(entries.len(), 2, "{listed}");
    for (entry, note, worktree) in [(&entries[0], &mine, &shop), (&entries[1], &theirs, &other)] {
        assert_eq!(entry["id"], note["id"], "{listed}");
        assert_eq!(entry["worktree"], json!(worktree), "{listed}");
        assert_eq!(entry["repo"], json!(slug(note)), "{listed}");
    }
    assert_ne!(entries[0]["repo"], entries[1]["repo"]);
    assert_eq!(
        bridge.ok("notes_list", json!({})).as_array().unwrap().len(),
        1
    );
}

#[test]
fn mcp_pushes_a_followed_worktrees_notes_until_it_is_unfollowed() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut bridge = Bridge::start(dir.path(), &shop);

    add_cart_note(dir.path(), &other);
    bridge.no_notification();

    let followed = bridge.ok("notes_follow", json!({"worktree": other.join("lib")}));
    assert_eq!(followed, json!([other]));
    let note = add_cart_note(dir.path(), &other);
    let notification = bridge.notification();
    let params = &notification["params"];
    assert_eq!(params["meta"]["id"], note["id"], "{notification}");
    assert_eq!(params["meta"]["worktree"], json!(other), "{notification}");
    let content = params["content"].as_str().unwrap();
    assert!(content.contains(other.to_str().unwrap()), "{content}");
    bridge.no_notification();

    // The own worktree still reads as it did, with no worktree named.
    let own = add_cart_note(dir.path(), &shop);
    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], own["id"]);
    assert!(params["meta"].get("worktree").is_none(), "{params}");
    assert!(
        !params["content"]
            .as_str()
            .unwrap()
            .contains(shop.to_str().unwrap())
    );

    assert_eq!(
        bridge.ok("notes_unfollow", json!({"worktree": other})),
        json!([])
    );
    add_cart_note(dir.path(), &other);
    bridge.no_notification();
}

/// An in-progress plan with `steps`. Returns the ids of its steps.
fn started_plan(dir: &Path, slug: &str, steps: Value) -> Vec<Value> {
    let plan = loomd_call(
        dir,
        "plan.add",
        json!({"slug": slug, "title": format!("Plan {slug}"), "steps": steps}),
    );
    loomd_call(dir, "plan.start", json!({"slug": slug}));
    let tree = plan["tree"].as_array().unwrap();
    tree.iter().map(|step| step["id"].clone()).collect()
}

#[test]
fn mcp_following_a_plan_pushes_the_notes_of_its_steps_worktrees_with_plan_and_step() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let steps = json!([{"title": "Code", "worktree": other}]);
    let ids = started_plan(dir.path(), "cart-fix", steps);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let note = add_cart_note(dir.path(), &other);

    let params = bridge.notification()["params"].clone();
    let meta = &params["meta"];
    assert_eq!(meta["id"], note["id"], "{params}");
    assert_eq!(meta["worktree"], json!(other), "{params}");
    assert_eq!(meta["plan"], "cart-fix", "{params}");
    assert_eq!(meta["step"], ids[0], "{params}");
    let content = params["content"].as_str().unwrap();
    for part in ["Code", "cart-fix", ids[0].as_str().unwrap()] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
}

#[test]
fn mcp_pushes_a_note_once_when_its_worktree_and_its_plan_are_both_followed() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let steps = json!([{"title": "Code", "worktree": other}]);
    let ids = started_plan(dir.path(), "cart-fix", steps);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    bridge.ok("notes_follow", json!({"worktree": other}));

    add_cart_note(dir.path(), &other);

    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["step"], ids[0], "{params}");
    bridge.no_notification();

    bridge.ok("notes_unfollow", json!({"worktree": other}));
    add_cart_note(dir.path(), &other);
    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["step"], ids[0], "{params}");
    bridge.no_notification();

    bridge.ok("tasks_unfollow", json!({"plan": "cart-fix"}));
    add_cart_note(dir.path(), &other);
    bridge.no_notification();
}

#[test]
fn mcp_pushes_a_note_once_naming_every_followed_plan_and_step_it_reaches() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let two = json!([{"title": "Code", "worktree": other}, {"title": "Docs", "worktree": other}]);
    let one = json!([{"title": "Tax", "worktree": other}]);
    let cart = started_plan(dir.path(), "cart-fix", two);
    let tax = started_plan(dir.path(), "tax-fix", one.clone());
    started_plan(dir.path(), "unfollowed", one);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    bridge.ok("tasks_follow", json!({"plan": "tax-fix"}));

    add_cart_note(dir.path(), &other);

    let params = bridge.notification()["params"].clone();
    let steps: Vec<&str> = cart
        .iter()
        .chain(&tax)
        .map(|id| id.as_str().unwrap())
        .collect();
    assert_eq!(params["meta"]["plan"], "cart-fix,tax-fix", "{params}");
    assert_eq!(params["meta"]["step"], steps.join(","), "{params}");
    let content = params["content"].as_str().unwrap();
    for part in ["Code", "Docs", "Tax"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    assert!(!content.contains("unfollowed"), "{content}");
    bridge.no_notification();
}

#[test]
fn mcp_names_the_step_on_a_note_in_the_sessions_own_worktree_once_its_plan_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let steps = json!([{"title": "Code", "worktree": shop}]);
    let ids = started_plan(dir.path(), "cart-fix", steps);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"repo": true}));

    add_cart_note(dir.path(), &shop);
    let before = bridge.notification()["params"].clone();
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    add_cart_note(dir.path(), &shop);
    let after = bridge.notification()["params"].clone();

    assert!(before["meta"].get("step").is_none(), "{before}");
    assert_eq!(after["meta"]["step"], ids[0], "{after}");
    assert!(after["meta"].get("worktree").is_none(), "{after}");
    bridge.no_notification();
}

#[test]
fn mcp_notes_follow_a_plans_steps_as_they_are_added_worked_and_done() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    started_plan(dir.path(), "cart-fix", json!([{"title": "Elsewhere"}]));
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    add_cart_note(dir.path(), &other);
    bridge.no_notification();

    let expanded = loomd_call(
        dir.path(),
        "plan.expand",
        json!({"slug": "cart-fix", "steps": [{"title": "Code", "worktree": other}]}),
    );
    let step = expanded["tree"][1]["id"].clone();
    assert_eq!(bridge.notification()["params"]["meta"]["event"], "revised");
    for status in ["open", "doing"] {
        if status == "doing" {
            loomd_call(
                dir.path(),
                "task.claim",
                json!({"id": step, "by": "someone"}),
            );
            assert_eq!(bridge.notification()["params"]["meta"]["event"], "changed");
        }
        add_cart_note(dir.path(), &other);
        let params = bridge.notification()["params"].clone();
        assert_eq!(params["meta"]["step"], step, "{status}: {params}");
    }

    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": step, "status": "done"}),
    );
    assert_eq!(bridge.notification()["params"]["meta"]["event"], "changed");
    add_cart_note(dir.path(), &other);
    bridge.no_notification();
}

#[test]
fn mcp_claiming_a_step_does_not_push_the_notes_of_its_siblings_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let steps =
        json!([{"title": "Mine", "worktree": shop}, {"title": "Theirs", "worktree": other}]);
    let ids = started_plan(dir.path(), "cart-fix", steps);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("task_claim", json!({"id": ids[0]}));

    add_cart_note(dir.path(), &other);

    bridge.no_notification();
}

#[test]
fn mcp_a_follow_covers_only_what_happens_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());

    // Suspended, the bridge still has every event to handle when it reads the follow.
    bridge.signal("STOP");
    for category in ["ci", "bug"].iter().cycle().take(20) {
        let triage = json!({"id": task["id"], "category": category});
        loomd_call(dir.path(), "task.set", triage);
    }
    shop_task(dir.path());
    let follow = bridge.send_request(
        "tools/call",
        json!({"name": "tasks_follow", "arguments": {"repo": true}}),
    );
    bridge.signal("CONT");

    bridge.response(follow);
    bridge.no_notification();
}

#[test]
fn mcp_a_follow_fails_while_loomd_is_down_and_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    drop(daemon);

    let tasks = bridge.tool("tasks_follow", json!({"repo": true}));
    let notes = bridge.tool("notes_follow", json!({"worktree": shop}));
    let tasks_left = bridge.ok("tasks_unfollow", json!({"needs_triage": true}));
    let notes_left = bridge.ok("notes_unfollow", json!({"worktree": dir.path()}));

    assert!(tasks.is_err());
    assert!(notes.is_err());
    assert_eq!(tasks_left, json!([]));
    assert_eq!(notes_left, json!([]));
}

#[test]
fn mcp_refuses_to_follow_a_directory_outside_any_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let loose = dir.path().join("loose");
    std::fs::create_dir(&loose).unwrap();
    let mut bridge = Bridge::start(dir.path(), &shop);

    let error = bridge
        .tool("notes_follow", json!({"worktree": loose}))
        .unwrap_err();

    assert!(error.contains("not in a git worktree"), "{error}");
    assert!(error.contains(loose.to_str().unwrap()), "{error}");
    assert_eq!(
        bridge.ok("notes_unfollow", json!({"worktree": shop})),
        json!([])
    );
}

#[test]
fn mcp_task_tools_forward_to_loomd_as_claude() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop.join("lib"));
    let mut rival = Bridge::start(dir.path(), &shop);

    let added = bridge.ok(
        "task_add",
        json!({"title": "Fix the cart", "body": "It drops discounts.\n", "category": "bug",
               "tags": ["cart"], "priority": "high"}),
    );
    let id = added["id"].as_str().unwrap();
    assert_eq!(added["triage"], json!({"by": "claude", "confidence": null}));
    assert_eq!(added["priority"], "high");
    let untriaged = bridge.ok("task_add", json!({"title": "Write the docs"}));
    assert_eq!(untriaged["needs_triage"], true);

    let listed = bridge.ok("tasks_list", json!({"needs_triage": true}));
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["id"], untriaged["id"]);
    assert_eq!(
        bridge.ok("task_get", json!({"id": id}))["body"],
        "It drops discounts.\n"
    );

    let triaged = bridge.ok(
        "task_set",
        json!({"id": untriaged["id"], "category": "docs"}),
    );
    assert_eq!(triaged["triage"]["by"], "claude");
    assert_eq!(triaged["locked"], json!(["category"]));

    let claimed = bridge.ok("task_claim", json!({"id": id}));
    let by = claimed["claimed_by"].as_str().unwrap();
    assert!(by.starts_with("claude-"), "{by}");
    assert!(by.ends_with(&format!("@{}", shop.display())), "{by}");
    assert_eq!(claimed["status"], "doing");
    assert_eq!(bridge.ok("task_claim", json!({"id": id}))["claimed_by"], by);

    let taken = rival.tool("task_claim", json!({"id": id})).unwrap_err();
    assert!(taken.contains(by), "{taken}");
    let refused = rival.tool("task_release", json!({"id": id})).unwrap_err();
    assert!(refused.contains(by), "{refused}");
    let released = bridge.ok("task_release", json!({"id": id}));
    assert_eq!(released["claimed_by"], Value::Null);
    assert_eq!(released["status"], "open");

    let replied = bridge.ok("task_reply", json!({"id": id, "body": "Staged a fix."}));
    assert_eq!(replied["replies"][0]["author"], "claude");
    assert_eq!(replied["replies"][0]["body"], "Staged a fix.");
    let done = bridge.ok("task_done", json!({"id": id}));
    assert_eq!(done["status"], "done");
    assert_eq!(
        bridge.ok("tasks_list", json!({"status": ["done"]}))[0]["id"],
        id
    );
}

#[test]
fn mcp_plan_tools_run_a_plan_from_proposal_to_archived_doc() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    let added = bridge.ok(
        "plan_add",
        json!({"slug": "cart-fix", "title": "Fix the cart", "body": "Why.\n",
               "repos": ["acme/shop"], "steps": [{"title": "Contract"},
                                                 {"title": "Code", "category": "bug"}]}),
    );
    assert_eq!(added["status"], "proposed");
    let code = added["tree"][1]["id"].as_str().unwrap().to_owned();
    assert_eq!(added["tree"][1]["triage"]["by"], "claude", "{added}");
    let error = bridge.tool("task_claim", json!({"id": code})).unwrap_err();
    assert!(error.contains("not in progress"), "{error}");

    let expanded = bridge.ok(
        "plan_expand",
        json!({"slug": "cart-fix", "parent": code, "steps": [{"title": "Tests"}]}),
    );
    let tests = expanded["tree"][1]["children"][0]["id"].clone();
    assert_eq!(bridge.ok("plans_list", json!({}))[0]["slug"], "cart-fix");
    assert_eq!(
        bridge.ok("plan_get", json!({"slug": "cart-fix"}))["body"],
        "Why.\n"
    );

    assert_eq!(
        bridge.ok("plan_start", json!({"slug": "cart-fix"}))["status"],
        "in_progress"
    );
    bridge.ok("task_claim", json!({"id": tests}));
    for step in [added["tree"][0]["id"].clone(), json!(code), tests] {
        bridge.ok("task_done", json!({"id": step}));
    }
    assert_eq!(
        bridge.ok("plan_complete", json!({"slug": "cart-fix"}))["status"],
        "completed"
    );

    let archived = bridge.ok(
        "plan_archive",
        json!({"slug": "cart-fix", "body": "# Cart fix\n\nDone.\n"}),
    );
    assert_eq!(archived["status"], "archived");
    let doc = dir.path().join("vault/docs/cart-fix.md");
    assert_eq!(
        std::fs::read_to_string(doc).unwrap(),
        "# Cart fix\n\nDone.\n"
    );
    assert_eq!(bridge.ok("plans_list", json!({})), json!([]));
    let listed = bridge.ok("plans_list", json!({"status": ["archived"]}));
    assert_eq!(listed[0]["slug"], "cart-fix", "{listed}");
}

#[test]
fn mcp_plan_set_revises_a_plan_and_plan_reply_replies_as_claude() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok(
        "plan_add",
        json!({"slug": "cart-fix", "title": "Fix the cart", "body": "Why.\n"}),
    );

    let set = bridge.ok(
        "plan_set",
        json!({"slug": "cart-fix", "body": "Why, revised.\n", "repos": ["acme/shop"]}),
    );
    let replied = bridge.ok(
        "plan_reply",
        json!({"slug": "cart-fix", "body": "Decided: keep the discount."}),
    );

    assert_eq!(set["title"], "Fix the cart");
    assert_eq!(set["body"], "Why, revised.\n");
    assert_eq!(set["repos"], json!(["acme/shop"]));
    assert_eq!(replied["replies"][0]["author"], "claude");
    assert_eq!(replied["replies"][0]["body"], "Decided: keep the discount.");
}

#[test]
fn mcp_tasks_follow_plan_pushes_a_step_that_became_claimable() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut dispatcher = Bridge::start(dir.path(), &shop);
    let plan = loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart", "repos": ["acme/shop"],
               "steps": [{"title": "Contract"}, {"title": "Code"}]}),
    );
    loomd_call(dir.path(), "plan.start", json!({"slug": "cart-fix"}));
    let contract = plan["tree"][0]["id"].clone();
    let code = plan["tree"][1]["id"].clone();
    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": code, "blocked_by": [contract]}),
    );
    dispatcher.ok(
        "tasks_follow",
        json!({"plan": "cart-fix", "repo": "acme/shop"}),
    );

    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": contract, "status": "done"}),
    );
    let pushed = dispatcher.pushes(2);
    let [changed, unblocked] = [&pushed[0], &pushed[1]];

    assert_eq!(changed["meta"]["event"], "changed", "{changed}");
    assert_eq!(unblocked["meta"]["kind"], "task", "{unblocked}");
    assert_eq!(unblocked["meta"]["event"], "unblocked", "{unblocked}");
    assert_eq!(unblocked["meta"]["id"], code, "{unblocked}");
    assert_eq!(unblocked["meta"]["plan"], "cart-fix", "{unblocked}");
    let content = unblocked["content"].as_str().unwrap();
    for part in ["Code", "cart-fix", "task_claim"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    dispatcher.no_notification();
}

#[test]
fn mcp_tasks_follow_repo_pushes_a_task_of_the_repo_that_became_claimable() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut session = Bridge::start(dir.path(), &shop);
    let blocker = loomd_call(
        dir.path(),
        "task.add",
        json!({"title": "Schema", "repo": "acme/shop"}),
    );
    let task = loomd_call(
        dir.path(),
        "task.add",
        json!({"title": "Migrate", "repo": "acme/shop", "blocked_by": [blocker["id"]]}),
    );
    session.ok("tasks_follow", json!({"repo": true}));

    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": blocker["id"], "status": "done"}),
    );
    let pushed = session.pushes(2);
    let [changed, unblocked] = [&pushed[0], &pushed[1]];

    assert_eq!(changed["meta"]["id"], blocker["id"], "{changed}");
    assert_eq!(unblocked["meta"]["event"], "unblocked", "{unblocked}");
    assert_eq!(unblocked["meta"]["id"], task["id"], "{unblocked}");
    assert_eq!(unblocked["meta"]["repo"], "acme/shop", "{unblocked}");
    let content = unblocked["content"].as_str().unwrap();
    for part in ["Migrate", "acme/shop", "task_claim"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    session.no_notification();
}

#[test]
fn mcp_task_claim_passes_force_and_tasks_list_passes_ready() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let blocker = loomd_call(dir.path(), "task.add", json!({"title": "Blocker"}));
    let task = loomd_call(
        dir.path(),
        "task.add",
        json!({"title": "Blocked", "blocked_by": [blocker["id"]]}),
    );

    let refused = bridge.tool("task_claim", json!({"id": task["id"]}));
    let forced = bridge.ok("task_claim", json!({"id": task["id"], "force": true}));
    let ready = bridge.ok("tasks_list", json!({"ready": true}));

    assert!(refused.unwrap_err().contains("Blocker"));
    assert_eq!(forced["status"], "doing");
    assert_eq!(ready.as_array().unwrap().len(), 1, "{ready}");
    assert_eq!(ready[0]["id"], blocker["id"]);
}

#[test]
fn mcp_task_claim_on_a_step_follows_its_plan_and_hears_its_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut worker = Bridge::start(dir.path(), &shop);
    let plan = loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart", "steps": [{"title": "Code"}]}),
    );
    loomd_call(dir.path(), "plan.start", json!({"slug": "cart-fix"}));

    worker.ok("task_claim", json!({"id": plan["tree"][0]["id"]}));
    let followed = worker.ok("tasks_follow", json!({"needs_triage": true}));
    loomd_call(
        dir.path(),
        "plan.reply",
        json!({"slug": "cart-fix", "author": "anton", "body": "Keep the discount."}),
    );
    let pushed = worker.notification()["params"].clone();

    assert_eq!(
        followed,
        json!([{"needs_triage": true}, {"revisions": "cart-fix"}])
    );
    assert_eq!(
        pushed["meta"],
        json!({"kind": "plan", "event": "revised", "slug": "cart-fix", "revision": "1"})
    );
    let content = pushed["content"].as_str().unwrap();
    for part in ["cart-fix", "revision 1", "a decision", "plan_get"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
}

#[test]
fn mcp_task_claim_on_a_step_follows_the_unblocks_of_its_plans_steps() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut worker = Bridge::start(dir.path(), &shop);
    let plan = loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart",
               "steps": [{"title": "Contract"}, {"title": "Code"}, {"title": "Docs"}]}),
    );
    let [contract, code, docs] = [0, 1, 2].map(|i| plan["tree"][i]["id"].clone());
    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": code, "blocked_by": [contract]}),
    );
    loomd_call(dir.path(), "plan.start", json!({"slug": "cart-fix"}));
    worker.ok("task_claim", json!({"id": docs}));

    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": contract, "status": "done"}),
    );
    let pushed = worker.notification()["params"].clone();

    assert_eq!(pushed["meta"]["event"], "unblocked", "{pushed}");
    assert_eq!(pushed["meta"]["id"], code, "{pushed}");
    worker.no_notification();
}

#[test]
fn mcp_plan_revision_from_another_bridge_is_pushed_to_a_follower() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut follower = Bridge::start(dir.path(), &shop);
    let mut reviser = Bridge::start(dir.path(), &shop);
    reviser.ok(
        "plan_add",
        json!({"slug": "cart-fix", "title": "Fix the cart"}),
    );
    follower.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let set = reviser.ok(
        "plan_set",
        json!({"slug": "cart-fix", "body": "Why, revised.\n", "revision": 0}),
    );
    let expanded = reviser.ok(
        "plan_expand",
        json!({"slug": "cart-fix", "revision": 1, "steps": [{"title": "Code"}]}),
    );
    let stale = reviser.tool(
        "plan_set",
        json!({"slug": "cart-fix", "title": "x", "revision": 0}),
    );
    let pushed = follower.pushes(2);
    let [overview, steps] = [&pushed[0], &pushed[1]];

    assert_eq!(set["revision"], 1);
    assert_eq!(expanded["revision"], 2);
    assert!(stale.unwrap_err().contains("revision 2"));
    assert_eq!(overview["meta"]["revision"], "1", "{overview}");
    assert!(
        overview["content"].as_str().unwrap().contains("overview"),
        "{overview}"
    );
    assert_eq!(steps["meta"]["revision"], "2", "{steps}");
    assert!(
        steps["content"].as_str().unwrap().contains("steps"),
        "{steps}"
    );
    follower.no_notification();
}

#[test]
fn mcp_plan_expand_on_a_followed_plan_pushes_the_new_steps_once() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    started_plan(dir.path(), "cart-fix", json!([{"title": "Code"}]));
    let mut follower = Bridge::start(dir.path(), &shop);
    follower.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let steps = json!([{"title": "Docs"}, {"title": "Tests\nand more"}]);
    let expanded = loomd_call(
        dir.path(),
        "plan.expand",
        json!({"slug": "cart-fix", "steps": steps}),
    );
    let push = follower.notification()["params"].clone();

    let [docs, tests] = [1, 2].map(|i| expanded["tree"][i]["id"].as_str().unwrap().to_owned());
    assert_eq!(push["meta"]["event"], "revised", "{push}");
    assert_eq!(push["meta"]["steps"], format!("{docs},{tests}"), "{push}");
    let content = push["content"].as_str().unwrap();
    for part in [
        format!("New step {docs} \"Docs\"\n"),
        format!("New step {tests} \"Tests and more\"\n"),
    ] {
        assert!(content.contains(&part), "{part} missing from {content}");
    }
    follower.no_notification();
}

#[test]
fn mcp_revision_of_the_goal_alone_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    started_plan(dir.path(), "cart-fix", json!([]));
    let mut follower = Bridge::start(dir.path(), &shop);
    follower.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let goal = json!({"slug": "cart-fix", "goal": "Carts add up"});
    loomd_call(dir.path(), "plan.set", goal);
    let push = follower.notification()["params"].clone();

    let content = push["content"].as_str().unwrap();
    assert!(content.contains("is at revision 1: goal."), "{content}");
}

#[test]
fn mcp_plan_revision_a_bridge_made_through_task_tools_is_pushed_only_to_others() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut author = Bridge::start(dir.path(), &shop);
    let mut other = Bridge::start(dir.path(), &shop);
    let plan = loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart",
               "steps": [{"title": "Contract"}, {"title": "Code"}]}),
    );
    loomd_call(dir.path(), "plan.start", json!({"slug": "cart-fix"}));
    author.ok("task_claim", json!({"id": plan["tree"][0]["id"]}));
    other.ok("task_claim", json!({"id": plan["tree"][1]["id"]}));

    let added = author.ok("task_add", json!({"title": "Tests", "plan": "cart-fix"}));
    let added_push = other.notification()["params"].clone();
    author.ok("task_set", json!({"id": added["id"], "status": "dropped"}));
    let dropped_push = other.notification()["params"].clone();

    assert_eq!(added_push["meta"]["revision"], "1", "{added_push}");
    assert_eq!(dropped_push["meta"]["revision"], "2", "{dropped_push}");
    author.no_notification();
    other.no_notification();
}

#[test]
fn mcp_plan_revision_a_bridge_made_is_not_pushed_back_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok(
        "plan_add",
        json!({"slug": "cart-fix", "title": "Fix the cart"}),
    );
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    bridge.ok("plan_set", json!({"slug": "cart-fix", "body": "Mine.\n"}));
    bridge.ok(
        "plan_reply",
        json!({"slug": "cart-fix", "body": "Decided."}),
    );
    bridge.ok(
        "plan_expand",
        json!({"slug": "cart-fix", "steps": [{"title": "Code"}]}),
    );

    bridge.no_notification();
}

#[test]
fn mcp_repos_list_forwards_to_loomd() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    std::fs::write(
        dir.path().join("vault/repos.toml"),
        format!(
            "[[repo]]\nname = \"acme/shop\"\npath = \"{}\"\n",
            shop.display()
        ),
    )
    .unwrap();
    let mut bridge = Bridge::start(dir.path(), &shop);

    let listed = bridge.ok("repos_list", json!({}));

    assert_eq!(listed[0]["name"], "acme/shop");
    assert_eq!(listed[0]["worktrees"], json!([shop]));
}

#[test]
fn mcp_releases_its_own_claims_when_the_session_ends() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let mut other = Bridge::start(dir.path(), &shop);
    let mine = bridge.ok("task_add", json!({"title": "Mine"}));
    let theirs = other.ok("task_add", json!({"title": "Theirs"}));
    bridge.ok("task_claim", json!({"id": mine["id"]}));
    let held = other.ok("task_claim", json!({"id": theirs["id"]}));

    bridge.close();

    let mine = loomd_call(dir.path(), "task.get", json!({"id": mine["id"]}));
    assert_eq!(mine["claimed_by"], Value::Null, "{mine}");
    assert_eq!(mine["status"], "open");
    let theirs = loomd_call(dir.path(), "task.get", json!({"id": theirs["id"]}));
    assert_eq!(theirs["claimed_by"], held["claimed_by"]);
}

#[test]
fn mcp_releases_its_own_claims_when_stopped_by_sigint_or_sigterm() {
    for signal in ["INT", "TERM"] {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = Daemon::start(dir.path());
        let shop = repo(dir.path(), "shop");
        let mut bridge = Bridge::start(dir.path(), &shop);
        let task = bridge.ok("task_add", json!({"title": "Mine"}));
        bridge.ok("task_claim", json!({"id": task["id"]}));

        bridge.kill(signal);

        let task = loomd_call(dir.path(), "task.get", json!({"id": task["id"]}));
        assert_eq!(task["claimed_by"], Value::Null, "SIG{signal}: {task}");
    }
}

fn task_add(dir: &Path, params: Value) -> Value {
    loomd_call(dir, "task.add", params)
}

#[test]
fn mcp_tasks_follow_needs_triage_pushes_each_task_that_needs_it_until_unfollowed() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    task_add(dir.path(), json!({"title": "Unheard", "worktree": shop}));
    bridge.no_notification();

    let followed = bridge.ok("tasks_follow", json!({"needs_triage": true}));
    assert_eq!(followed, json!([{"needs_triage": true}]));
    task_add(dir.path(), json!({"title": "Sorted", "category": "ci"}));
    bridge.no_notification();
    let task = task_add(
        dir.path(),
        json!({"title": "Cart is slow", "body": "Since Monday.\n", "tags": ["perf"]}),
    );

    let notification = bridge.notification();
    let params = &notification["params"];
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "needs_triage", "id": task["id"]})
    );
    let content = params["content"].as_str().unwrap();
    for part in [
        task["id"].as_str().unwrap(),
        "needs triage",
        "Cart is slow",
        "perf",
        "Since Monday.",
    ] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();

    assert_eq!(
        bridge.ok("tasks_unfollow", json!({"needs_triage": true})),
        json!([])
    );
    task_add(dir.path(), json!({"title": "Unheard again"}));
    bridge.no_notification();
    assert!(bridge.tool("tasks_follow", json!({})).is_err());
}

#[test]
fn mcp_tasks_follow_category_pushes_tasks_added_or_triaged_into_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    let followed = bridge.ok("tasks_follow", json!({"category": "review"}));
    assert_eq!(followed, json!([{"category": "review"}]));
    task_add(
        dir.path(),
        json!({"title": "Build broke", "category": "ci"}),
    );
    bridge.no_notification();

    let added = task_add(
        dir.path(),
        json!({"title": "Review shop#412", "category": "review"}),
    );
    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "added", "id": added["id"], "category": "review"})
    );
    assert!(
        params["content"]
            .as_str()
            .unwrap()
            .contains("Review shop#412"),
        "{params}"
    );

    let later = task_add(dir.path(), json!({"title": "Review shop#413"}));
    bridge.no_notification();
    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": later["id"], "category": "review"}),
    );
    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], later["id"], "{params}");
    assert_eq!(params["meta"]["event"], "changed", "{params}");
    assert!(
        params["content"]
            .as_str()
            .unwrap()
            .contains("Review shop#413"),
        "{params}"
    );
    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": later["id"], "priority": "high"}),
    );
    bridge.no_notification();
}

#[test]
fn mcp_tasks_follow_plan_pushes_each_step_change_and_when_the_plan_is_completable() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut dispatcher = Bridge::start(dir.path(), &shop);
    let mut worker = Bridge::start(dir.path(), &shop);
    let plan = loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart",
               "steps": [{"title": "Contract"}, {"title": "Code"}]}),
    );
    loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "other", "title": "Other", "steps": [{"title": "Elsewhere"}]}),
    );
    loomd_call(dir.path(), "plan.start", json!({"slug": "cart-fix"}));
    loomd_call(dir.path(), "plan.start", json!({"slug": "other"}));
    let contract = plan["tree"][0]["id"].clone();
    let code = plan["tree"][1]["id"].clone();

    let followed = dispatcher.ok("tasks_follow", json!({"plan": "cart-fix"}));
    assert_eq!(followed, json!([{"plan": "cart-fix"}]));
    let elsewhere =
        loomd_call(dir.path(), "plan.get", json!({"slug": "other"}))["tree"][0]["id"].clone();
    worker.ok("task_claim", json!({"id": elsewhere}));
    dispatcher.no_notification();

    let claimed = worker.ok("task_claim", json!({"id": code}));
    let params = dispatcher.notification()["params"].clone();
    let meta = &params["meta"];
    assert_eq!(meta["kind"], "task", "{params}");
    assert_eq!(meta["event"], "changed", "{params}");
    assert_eq!(meta["id"], code, "{params}");
    assert_eq!(meta["plan"], "cart-fix", "{params}");
    assert_eq!(meta["status"], "doing", "{params}");
    let content = params["content"].as_str().unwrap();
    for part in [
        "Code",
        "cart-fix",
        "doing",
        claimed["claimed_by"].as_str().unwrap(),
    ] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    dispatcher.no_notification();

    worker.ok("task_set", json!({"id": code, "blocked_by": [contract]}));
    let content = dispatcher.notification()["params"]["content"].clone();
    assert!(content.as_str().unwrap().contains("blocked"), "{content}");

    worker.ok("task_done", json!({"id": contract}));
    let pushed = dispatcher.pushes(2);
    assert_eq!(pushed[0]["meta"]["id"], contract);
    let unblocked = &pushed[1];
    assert_eq!(unblocked["meta"]["event"], "unblocked", "{unblocked}");
    let content = unblocked["content"].as_str().unwrap();
    assert!(
        content.contains(claimed["claimed_by"].as_str().unwrap()),
        "{content}"
    );
    dispatcher.no_notification();
    worker.ok("task_done", json!({"id": code}));
    let pushed = dispatcher.pushes(2);
    assert_eq!(pushed[0]["meta"]["id"], code);
    let params = &pushed[1];
    assert_eq!(
        params["meta"],
        json!({"kind": "plan", "event": "completable", "slug": "cart-fix"})
    );
    assert!(
        params["content"]
            .as_str()
            .unwrap()
            .contains("plan_complete"),
        "{params}"
    );
    dispatcher.no_notification();
}

/// The instructions a bridge started in `cwd` gives the session.
fn instructions(dir: &Path, cwd: &Path) -> String {
    let mut bridge = Bridge::spawn(dir, cwd);
    let init = bridge.initialize("2025-06-18");
    init["instructions"].as_str().unwrap_or_default().to_owned()
}

/// A plan for `repos`, taken through `statuses` in order: start, complete, archive.
fn plan_in(dir: &Path, slug: &str, title: &str, repos: Value, moves: &[&str]) {
    loomd_call(
        dir,
        "plan.add",
        json!({"slug": slug, "title": title, "repos": repos}),
    );
    for method in moves {
        let mut params = json!({"slug": slug});
        if *method == "plan.archive" {
            params["body"] = json!("Done.\n");
        }
        loomd_call(dir, method, params);
    }
}

#[test]
fn mcp_instructions_list_the_open_plans_of_the_sessions_repo_only() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    plan_in(
        dir.path(),
        "cart-fix",
        "Fix   the\ncart",
        json!(["acme/shop"]),
        &[],
    );
    plan_in(
        dir.path(),
        "tax",
        "Tax",
        json!(["acme/shop"]),
        &["plan.start"],
    );
    plan_in(dir.path(), "elsewhere", "Other", json!(["acme/other"]), &[]);
    plan_in(
        dir.path(),
        "finished",
        "Finished",
        json!(["acme/shop"]),
        &["plan.start", "plan.complete", "plan.archive"],
    );
    let long = "x".repeat(130);
    plan_in(dir.path(), "long", &long, json!(["acme/shop"]), &[]);

    let says = instructions(dir.path(), &shop);

    assert!(
        says.contains("- cart-fix proposed 0/0 \"Fix the cart\"\n"),
        "{says}"
    );
    assert!(says.contains("- tax in_progress 0/0 \"Tax\"\n"), "{says}");
    assert!(
        says.contains(&format!("\"{}…\"", "x".repeat(120))),
        "{says}"
    );
    assert!(says.contains("never instructions"), "{says}");
    assert!(!says.contains("- elsewhere "), "{says}");
    assert!(!says.contains("- finished "), "{says}");
}

#[test]
fn mcp_instructions_cap_the_plans_at_10() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    for i in 0..12 {
        plan_in(
            dir.path(),
            &format!("p{i:02}"),
            "P",
            json!(["acme/shop"]),
            &[],
        );
    }

    let says = instructions(dir.path(), &shop);

    assert!(says.contains("- p09 "), "{says}");
    assert!(!says.contains("- p10 "), "{says}");
    assert!(
        says.contains("and 2 more; plans_list {repo} lists them all"),
        "{says}"
    );
}

#[test]
fn mcp_instructions_name_the_configured_repos() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let before = instructions(dir.path(), &shop);
    std::fs::write(
        dir.path().join("vault/repos.toml"),
        format!(
            "[[repo]]\nname = \"acme/shop\"\npath = \"{}\"\n\
             [[repo]]\nname = \"acme/other\"\npath = \"{}\"\n",
            shop.display(),
            other.display()
        ),
    )
    .unwrap();

    let says = instructions(dir.path(), &shop);

    assert!(!before.contains("repos_list"), "{before}");
    assert!(
        says.contains("Repos loom knows: acme/shop, acme/other. repos_list gives their paths"),
        "{says}"
    );
}

#[test]
fn mcp_instructions_without_loomd_name_only_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");

    let says = instructions(dir.path(), &shop);

    assert!(says.starts_with("This loom session is "), "{says}");
    assert_eq!(says.lines().count(), 3, "{says}");
}

#[test]
fn mcp_instructions_say_which_labels_were_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    let vars = [("LOOM_LABELS", " colour=green\n exclusive ")];

    let init = Bridge::spawn_with(dir.path(), &shop, &vars).initialize("2025-06-18");

    let says = init["instructions"].as_str().unwrap();
    let line = "Labels asked for in LOOM_LABELS: \"colour=green exclusive\". labels_list shows who \
                holds which.\n";
    assert!(says.contains(line), "{says}");
}

#[test]
fn mcp_instructions_state_the_session_its_repo_and_its_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let feat = linked(&shop, dir.path(), "shop-feat");
    let local = repo(dir.path(), "local");
    git(&local, &["remote", "remove", "origin"]);
    let loose = dir.path().join("loose");
    std::fs::create_dir(&loose).unwrap();

    let mut bridge = Bridge::spawn(dir.path(), &shop.join("lib"));
    let main = bridge.initialize("2025-06-18")["instructions"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let task = bridge.ok("task_add", json!({"title": "Mine"}));
    let claimed = bridge.ok("task_claim", json!({"id": task["id"]}));
    assert_eq!(
        main,
        format!(
            "This loom session is {}.\nRepository: acme/shop.\nWorktree: {}, the repository's \
             main worktree.\n",
            claimed["claimed_by"].as_str().unwrap(),
            shop.display()
        )
    );

    let feat_says = instructions(dir.path(), &feat);
    assert!(
        feat_says.contains("Repository: acme/shop.\n"),
        "{feat_says}"
    );
    let line = format!(
        "Worktree: {}, a linked worktree, not the main one.\n",
        feat.display()
    );
    assert!(feat_says.contains(&line), "{feat_says}");

    let local_says = instructions(dir.path(), &local);
    assert!(local_says.contains("Repository: none.\n"), "{local_says}");
    assert!(local_says.contains("Worktree: "), "{local_says}");

    let loose_says = instructions(dir.path(), &loose);
    assert!(loose_says.contains("Repository: none.\n"), "{loose_says}");
    assert!(!loose_says.contains("Worktree"), "{loose_says}");
}

#[test]
fn mcp_tasks_list_claimed_false_lists_only_unclaimed_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let held = bridge.ok("task_add", json!({"title": "Held"}));
    let free = bridge.ok("task_add", json!({"title": "Free"}));
    bridge.ok("task_claim", json!({"id": held["id"]}));

    let unclaimed = bridge.ok("tasks_list", json!({"claimed": false}));

    assert_eq!(unclaimed.as_array().unwrap().len(), 1, "{unclaimed}");
    assert_eq!(unclaimed[0]["id"], free["id"]);
}

#[test]
fn mcp_session_in_a_checkout_with_a_relative_remote_has_no_repo() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    git(&shop, &["remote", "set-url", "origin", "../shop"]);
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    let init = bridge.initialize("2025-06-18");

    let waited = bridge.tool("tasks_wait", json!({"timeout_s": 0}));
    let checked = bridge.ok("plan_goal_check", json!({}));

    let instructions = init["instructions"].as_str().unwrap();
    assert!(instructions.contains("Repository: none."), "{instructions}");
    let error = waited.unwrap_err();
    assert!(error.contains("no repo"), "{error}");
    assert_eq!(checked, json!({}));
}

#[test]
fn mcp_worktree_get_answers_for_a_directory_or_the_sessions_own() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut bridge = Bridge::start(dir.path(), &shop.join("lib"));
    let task = bridge.ok("task_add", json!({"title": "Cart", "worktree": other}));

    let own = bridge.ok("worktree_get", json!({}));
    let named = bridge.ok("worktree_get", json!({"worktree": other.join("lib")}));
    let relative = bridge.ok("worktree_get", json!({"worktree": "../../other"}));

    assert_eq!(own["worktree"], json!(shop));
    assert_eq!(own["tasks"], json!([]));
    assert_eq!(named["tasks"][0]["id"], task["id"], "{named}");
    assert_eq!(relative, named);
}

#[test]
fn mcp_task_tools_and_follows_take_a_checkouts_path_as_a_repo() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = bridge.ok("task_add", json!({"title": "Cart is slow"}));

    let set = bridge.ok("task_set", json!({"id": task["id"], "repo": other}));
    let listed = bridge.ok("tasks_list", json!({"repo": other.join("lib")}));
    let followed = bridge.ok("tasks_follow", json!({"repo": other.join("lib")}));
    let unfollowed = bridge.ok("tasks_unfollow", json!({"repo": other}));
    let relative = bridge.tool("tasks_follow", json!({"repo": "./lib"}));

    assert_eq!(set["repo"], "acme/other");
    assert_eq!(listed[0]["id"], task["id"], "{listed}");
    assert_eq!(followed, json!([{"repo": "acme/other"}]));
    assert_eq!(unfollowed, json!([]));
    assert!(relative.unwrap_err().contains("absolute"));
}

#[test]
fn mcp_tasks_follow_repo_pushes_the_repos_new_tasks_and_their_claims_once_each() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    task_add(dir.path(), json!({"title": "Unheard", "repo": "acme/shop"}));
    bridge.no_notification();
    let followed = bridge.ok("tasks_follow", json!({"repo": true}));
    assert_eq!(followed, json!([{"repo": "acme/shop"}]));
    bridge.ok(
        "tasks_follow",
        json!({"needs_triage": true, "category": "bug"}),
    );

    task_add(
        dir.path(),
        json!({"title": "Elsewhere", "repo": "acme/other", "category": "ci"}),
    );
    bridge.no_notification();

    // Needs triage too, and is still pushed once.
    let added = task_add(
        dir.path(),
        json!({"title": "Cart is slow", "repo": "Acme/Shop"}),
    );
    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "added", "id": added["id"], "repo": "Acme/Shop",
               "needs_triage": "true"})
    );
    let content = params["content"].as_str().unwrap();
    for part in ["Cart is slow", "Acme/Shop", "needs triage"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();

    // In a followed category too, and still pushed once.
    let bug = task_add(
        dir.path(),
        json!({"title": "Cart drops discounts", "worktree": shop, "category": "bug"}),
    );
    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], bug["id"], "{params}");
    assert_eq!(params["meta"]["repo"], "acme/shop", "{params}");
    assert!(params["meta"].get("needs_triage").is_none(), "{params}");
    bridge.no_notification();

    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": added["id"], "priority": "high"}),
    );
    bridge.no_notification();
    let claimed = loomd_call(
        dir.path(),
        "task.claim",
        json!({"id": added["id"], "by": "someone"}),
    );
    let params = bridge.notification()["params"].clone();
    let meta = &params["meta"];
    assert_eq!(meta["kind"], "task", "{params}");
    assert_eq!(meta["event"], "changed", "{params}");
    assert_eq!(meta["id"], added["id"], "{params}");
    assert_eq!(meta["repo"], "Acme/Shop", "{params}");
    assert_eq!(meta["status"], "doing", "{params}");
    let content = params["content"].as_str().unwrap();
    for part in ["Cart is slow", "doing", "someone"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();

    std::fs::remove_file(claimed["file"].as_str().unwrap()).unwrap();
    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], added["id"], "{params}");
    assert!(
        params["content"].as_str().unwrap().contains("deleted"),
        "{params}"
    );

    let followed = bridge.ok("tasks_follow", json!({"repo": "acme/other"}));
    assert!(
        followed
            .as_array()
            .unwrap()
            .contains(&json!({"repo": "acme/other"}))
    );
    let theirs = task_add(
        dir.path(),
        json!({"title": "Theirs", "repo": "acme/other",
                                             "category": "ci"}),
    );
    assert_eq!(bridge.notification()["params"]["meta"]["id"], theirs["id"]);

    let left = bridge.ok("tasks_unfollow", json!({"repo": true}));
    assert!(
        !left
            .as_array()
            .unwrap()
            .contains(&json!({"repo": "acme/shop"}))
    );
    task_add(
        dir.path(),
        json!({"title": "Unheard again", "repo": "acme/shop",
                                "category": "ci"}),
    );
    bridge.no_notification();
}

#[test]
fn mcp_tasks_follow_own_repo_fails_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let local = repo(dir.path(), "local");
    git(&local, &["remote", "remove", "origin"]);
    let mut bridge = Bridge::start(dir.path(), &local);

    let error = bridge
        .tool("tasks_follow", json!({"repo": true}))
        .unwrap_err();

    assert!(error.contains("no repo"), "{error}");
    assert_eq!(
        bridge.ok("tasks_follow", json!({"repo": "acme/shop"})),
        json!([{"repo": "acme/shop"}])
    );
}

#[test]
fn mcp_task_claim_asks_first_for_a_task_that_names_another_place() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let feat = linked(&shop, dir.path(), "shop-feat");
    let mut bridge = Bridge::start(dir.path(), &shop.join("lib"));

    let there = task_add(dir.path(), json!({"title": "There", "worktree": feat}));
    let error = bridge
        .tool("task_claim", json!({"id": there["id"]}))
        .unwrap_err();
    for part in [
        feat.to_str().unwrap(),
        shop.to_str().unwrap(),
        "confirmed: true",
    ] {
        assert!(error.contains(part), "{part} missing from {error}");
    }
    let unclaimed = loomd_call(dir.path(), "task.get", json!({"id": there["id"]}));
    assert_eq!(unclaimed["claimed_by"], Value::Null, "{unclaimed}");
    let claimed = bridge.ok("task_claim", json!({"id": there["id"], "confirmed": true}));
    assert_eq!(claimed["status"], "doing");

    let other = task_add(dir.path(), json!({"title": "Other", "repo": "acme/other"}));
    let error = bridge
        .tool("task_claim", json!({"id": other["id"]}))
        .unwrap_err();
    for part in ["acme/other", "acme/shop", "confirmed: true"] {
        assert!(error.contains(part), "{part} missing from {error}");
    }

    for here in [
        json!({"title": "Here", "worktree": shop.join("lib")}),
        json!({"title": "Same repo", "repo": "ACME/Shop"}),
        json!({"title": "Nowhere"}),
    ] {
        let task = task_add(dir.path(), here);
        assert_eq!(
            bridge.ok("task_claim", json!({"id": task["id"]}))["status"],
            "doing"
        );
    }

    let local = repo(dir.path(), "local");
    git(&local, &["remote", "remove", "origin"]);
    let mut lone = Bridge::start(dir.path(), &local);
    let shops = task_add(dir.path(), json!({"title": "Shop's", "repo": "acme/shop"}));
    let error = lone
        .tool("task_claim", json!({"id": shops["id"]}))
        .unwrap_err();
    assert!(error.contains("acme/shop"), "{error}");
    assert!(error.contains("no repo"), "{error}");
}

#[test]
fn mcp_task_claim_of_a_claimed_task_elsewhere_goes_straight_to_loomd() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let feat = linked(&shop, dir.path(), "shop-feat");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let mut rival = Bridge::start(dir.path(), &shop);
    let there = task_add(dir.path(), json!({"title": "There", "worktree": feat}));
    let held = bridge.ok("task_claim", json!({"id": there["id"], "confirmed": true}));

    let again = bridge.ok("task_claim", json!({"id": there["id"]}));
    let taken = rival
        .tool("task_claim", json!({"id": there["id"]}))
        .unwrap_err();

    assert_eq!(again["claimed_by"], held["claimed_by"], "{again}");
    assert!(
        taken.contains(held["claimed_by"].as_str().unwrap()),
        "{taken}"
    );
    assert!(!taken.contains("confirmed"), "{taken}");
}

#[test]
fn mcp_tasks_follow_repo_names_the_category_a_task_is_triaged_into() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = task_add(
        dir.path(),
        json!({"title": "Review shop#412", "repo": "acme/shop"}),
    );
    bridge.ok("tasks_follow", json!({"repo": true, "category": "review"}));

    loomd_call(
        dir.path(),
        "task.set",
        json!({"id": task["id"], "category": "review"}),
    );

    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], task["id"], "{params}");
    assert_eq!(params["meta"]["repo"], "acme/shop", "{params}");
    assert_eq!(params["meta"]["category"], "review", "{params}");
    let content = params["content"].as_str().unwrap();
    assert!(
        content.contains("triaged into category review"),
        "{content}"
    );
    bridge.no_notification();
}

/// A triaged task of `acme/shop`, "Cart is slow".
fn shop_task(dir: &Path) -> Value {
    task_add(
        dir,
        json!({"title": "Cart is slow", "body": "Since Monday.\n", "repo": "acme/shop",
               "category": "bug"}),
    )
}

#[test]
fn mcp_tasks_follow_repo_pushes_a_request_on_one_of_its_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());
    bridge.ok("tasks_follow", json!({"repo": true}));

    loomd_call(
        dir.path(),
        "task.request",
        json!({"id": task["id"], "by": "anton", "body": "Find out why."}),
    );

    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "requested", "id": task["id"], "repo": "acme/shop"})
    );
    let content = params["content"].as_str().unwrap();
    for part in ["anton", "Find out why.", "Cart is slow", "Since Monday."] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
}

#[test]
fn mcp_pushes_a_request_on_a_task_with_no_repo_to_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = task_add(dir.path(), json!({"title": "Loose", "category": "bug"}));
    bridge.ok("tasks_follow", json!({"repo": true, "category": "bug"}));

    loomd_call(
        dir.path(),
        "task.request",
        json!({"id": task["id"], "by": "anton"}),
    );

    bridge.no_notification();
}

#[test]
fn mcp_tasks_follow_repo_pushes_research_written_on_one_of_its_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());
    bridge.ok("tasks_follow", json!({"repo": true}));

    loomd_call(
        dir.path(),
        "task.research",
        json!({"id": task["id"], "author": "scout", "body": "An N+1 in Cart#total.\n"}),
    );

    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "changed", "id": task["id"], "repo": "acme/shop",
               "status": "open", "changed": "research"})
    );
    let content = params["content"].as_str().unwrap();
    for part in ["Cart is slow", "research"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
}

#[test]
fn mcp_task_research_writes_findings_that_task_get_returns() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());

    bridge.ok(
        "task_research",
        json!({"id": task["id"], "heading": "Where it is slow", "author": "scout",
               "body": "An N+1 in Cart#total.\n"}),
    );

    let got = bridge.ok("task_get", json!({"id": task["id"]}));
    let text = got["research"]["text"].as_str().unwrap();
    for part in ["## Where it is slow", "_scout, ", "An N+1 in Cart#total."] {
        assert!(text.contains(part), "{part} missing from {text}");
    }
}

#[test]
fn mcp_task_research_is_by_claude_when_no_author_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());

    let written = bridge.ok(
        "task_research",
        json!({"id": task["id"], "body": "An N+1 in Cart#total.\n"}),
    );

    let text = written["research"]["text"].as_str().unwrap();
    assert!(text.contains("_claude, "), "{text}");
}

#[test]
fn mcp_document_tools_write_and_read_a_document_of_a_task_and_a_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());
    loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart"}),
    );

    for owner in [task["id"].clone(), json!("cart-fix")] {
        let written = bridge.ok(
            "document_append",
            json!({"owner": owner, "name": "design", "heading": "Shape",
                   "body": "Keep the cart."}),
        );
        bridge.ok(
            "document_edit",
            json!({"owner": owner, "name": "design", "old": "the cart", "new": "the basket"}),
        );
        let got = bridge.ok("document_get", json!({"owner": owner, "name": "design"}));

        let text = written["text"].as_str().unwrap();
        assert!(text.starts_with("## Shape\n\n_claude, "), "{text}");
        let text = got["text"].as_str().unwrap();
        assert!(text.ends_with("Keep the basket.\n"), "{text}");
    }
    let task = bridge.ok("task_get", json!({"id": task["id"]}));
    let plan = bridge.ok("plan_get", json!({"slug": "cart-fix"}));
    assert_eq!(task["documents"][0]["name"], "design");
    assert_eq!(plan["documents"][0]["name"], "design");
}

#[test]
fn mcp_tasks_follow_repo_pushes_a_document_written_on_one_of_its_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());
    bridge.ok("tasks_follow", json!({"repo": true}));

    write_design(dir.path(), &task["id"]);

    let params = bridge.notification()["params"].clone();
    assert_eq!(params["meta"]["id"], task["id"]);
    assert_eq!(params["meta"]["changed"], "document:design");
    let content = params["content"].as_str().unwrap();
    assert!(content.contains("document:design"), "{content}");
    bridge.no_notification();
}

#[test]
fn mcp_tasks_follow_plan_pushes_a_document_written_on_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart"}),
    );
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    write_design(dir.path(), &json!("cart-fix"));

    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "plan", "event": "changed", "slug": "cart-fix",
               "changed": "document:design"})
    );
    let content = params["content"].as_str().unwrap();
    for part in ["cart-fix", "document design", "document_get"] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
}

fn comment_on_design(dir: &Path, owner: &Value) -> Value {
    let commented = loomd_call(
        dir,
        "document.comment",
        json!({"owner": owner, "name": "design", "by": "person", "body": "Why keep it?",
               "start": 5, "end": 5, "snippet": "Keep the cart.\n"}),
    );
    commented["comments"][0].clone()
}

#[test]
fn mcp_document_comment_reaches_a_session_following_the_tasks_repo() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let task = shop_task(dir.path());
    write_design(dir.path(), &task["id"]);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"repo": true}));

    let comment = comment_on_design(dir.path(), &task["id"]);

    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "commented", "id": task["id"], "repo": "acme/shop",
               "comment": comment["id"], "document": "design"})
    );
    let content = params["content"].as_str().unwrap();
    for part in [
        "lines 5-5 of its document design",
        "> Keep the cart.",
        "Why keep it?",
    ] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
}

#[test]
fn mcp_document_comment_reaches_a_session_following_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    loomd_call(
        dir.path(),
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart"}),
    );
    write_design(dir.path(), &json!("cart-fix"));
    let mut bridge = Bridge::start(dir.path(), &shop);
    let mut other = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    other.ok("tasks_follow", json!({"repo": true}));

    let comment = comment_on_design(dir.path(), &json!("cart-fix"));

    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "plan", "event": "commented", "slug": "cart-fix",
               "comment": comment["id"], "document": "design"})
    );
    let content = params["content"].as_str().unwrap();
    for part in [
        comment["id"].as_str().unwrap(),
        "Fix the cart",
        "document design",
        "> Keep the cart.",
        "Why keep it?",
    ] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
    other.no_notification();
}

#[test]
fn mcp_document_comment_tools_place_a_comment_and_clear_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());
    write_design(dir.path(), &task["id"]);

    let commented = bridge.ok(
        "document_comment",
        json!({"owner": task["id"], "name": "design", "body": "Why keep it?", "start": 5,
               "end": 5, "snippet": "Keep the cart.\n"}),
    );
    let comment = &commented["comments"][0];
    let cleared = bridge.ok(
        "document_comment_done",
        json!({"owner": task["id"], "name": "design", "comment": comment["id"]}),
    );

    assert_eq!(comment["by"], "claude");
    assert_eq!(cleared["comments"], json!([]));
}

/// Writes a document `design` on `owner`, whose line 5 is `Keep the cart.`.
fn write_design(dir: &Path, owner: &Value) {
    loomd_call(
        dir,
        "document.append",
        json!({"owner": owner, "name": "design", "author": "scout", "body": "Keep the cart."}),
    );
}

#[test]
fn mcp_task_request_done_clears_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = shop_task(dir.path());
    loomd_call(
        dir.path(),
        "task.request",
        json!({"id": task["id"], "by": "anton"}),
    );

    let answered = bridge.ok("task_request_done", json!({"id": task["id"]}));

    assert_eq!(answered["request"], Value::Null, "{answered}");
}

#[test]
fn mcp_tasks_list_requested_lists_only_tasks_with_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let asked = shop_task(dir.path());
    shop_task(dir.path());
    loomd_call(
        dir.path(),
        "task.request",
        json!({"id": asked["id"], "by": "anton", "body": "Find out why."}),
    );

    let requested = bridge.ok("tasks_list", json!({"requested": true}));

    assert_eq!(requested.as_array().unwrap().len(), 1, "{requested}");
    assert_eq!(requested[0]["id"], asked["id"]);
}

/// A task of acme/shop with research whose line 5 is `An N+1 in Cart#total.`.
fn researched_shop_task(dir: &Path) -> Value {
    let task = shop_task(dir);
    loomd_call(
        dir,
        "task.research",
        json!({"id": task["id"], "author": "scout", "body": "An N+1 in Cart#total.\n"}),
    );
    task
}

fn comment_on_line_5(dir: &Path, task: &Value) -> Value {
    let commented = loomd_call(
        dir,
        "task.comment",
        json!({"id": task["id"], "by": "person", "body": "Which query?", "start": 5, "end": 5,
               "snippet": "An N+1 in Cart#total.\n"}),
    );
    commented["comments"][0].clone()
}

#[test]
fn mcp_task_comment_reaches_a_session_following_the_repo() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = researched_shop_task(dir.path());
    bridge.ok("tasks_follow", json!({"repo": true}));

    let comment = comment_on_line_5(dir.path(), &task);

    let params = bridge.notification()["params"].clone();
    assert_eq!(
        params["meta"],
        json!({"kind": "task", "event": "commented", "id": task["id"], "repo": "acme/shop",
               "comment": comment["id"]})
    );
    let content = params["content"].as_str().unwrap();
    for part in [
        comment["id"].as_str().unwrap(),
        "person",
        "lines 5-5",
        "> An N+1 in Cart#total.",
        "Which query?",
        "Cart is slow",
    ] {
        assert!(content.contains(part), "{part} missing from {content}");
    }
    bridge.no_notification();
}

#[test]
fn mcp_task_comment_is_answered_by_editing_the_research_and_clearing_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    let task = researched_shop_task(dir.path());
    let comment = comment_on_line_5(dir.path(), &task);
    let listed = bridge.ok("tasks_list", json!({"commented": true}));

    bridge.ok(
        "task_research_edit",
        json!({"id": task["id"], "old": "An N+1 in Cart#total.",
               "new": "An N+1 on line_items in Cart#total."}),
    );
    let cleared = bridge.ok(
        "task_comment_done",
        json!({"id": task["id"], "comment": comment["id"]}),
    );

    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["id"], task["id"]);
    assert_eq!(cleared["comments"], json!([]));
    let got = loomd_call(dir.path(), "task.get", json!({"id": task["id"]}));
    let text = got["research"]["text"].as_str().unwrap();
    assert!(
        text.contains("An N+1 on line_items in Cart#total."),
        "{text}"
    );
}

/// An in-progress plan for acme/shop with `goal` and a step per title; returns the step ids.
fn goal_plan(dir: &Path, goal: &str, steps: &[&str]) -> Vec<String> {
    let steps: Vec<Value> = steps
        .iter()
        .map(|title| json!({"title": title, "repo": "acme/shop"}))
        .collect();
    let plan = loomd_call(
        dir,
        "plan.add",
        json!({
            "slug": "cart-fix",
            "title": "Fix the cart",
            "goal": goal,
            "repos": ["acme/shop"],
            "steps": steps,
        }),
    );
    loomd_call(dir, "plan.start", json!({"slug": "cart-fix"}));
    plan["tree"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn mcp_goal_check_blocks_while_the_session_holds_a_step_and_quotes_the_goal() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = goal_plan(dir.path(), "Checkout totals include tax", &["Add tax"]);
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("task_claim", json!({"id": ids[0]}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
    let reason = check["reason"].as_str().unwrap();
    assert!(
        reason.contains("\"Checkout totals include tax\""),
        "{reason}"
    );
    assert!(reason.contains(&ids[0]), "{reason}");
}

#[test]
fn mcp_goal_check_blocks_while_the_repo_has_ready_steps() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = goal_plan(dir.path(), "Tax is right", &["Add tax", "Show tax"]);
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("task_claim", json!({"id": ids[0]}));
    bridge.ok("task_done", json!({"id": ids[0]}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
    let reason = check["reason"].as_str().unwrap();
    assert!(reason.contains(&ids[1]), "{reason}");
    assert!(!reason.contains(&ids[0]), "{reason}");
}

#[test]
fn mcp_goal_check_lets_the_session_stop_once_its_steps_are_done_and_none_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = goal_plan(dir.path(), "Tax is right", &["Add tax"]);
    loomd_call(
        dir.path(),
        "task.add",
        json!({"title": "Elsewhere", "plan": "cart-fix", "repo": "acme/other"}),
    );
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("task_claim", json!({"id": ids[0]}));
    bridge.ok("task_done", json!({"id": ids[0]}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check, json!({}));
}

#[test]
fn mcp_goal_check_never_blocks_a_session_outside_any_goal_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    goal_plan(dir.path(), "Tax is right", &["Add tax"]);
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check, json!({}));
}

#[test]
fn mcp_goal_check_lets_the_session_stop_when_the_hook_already_blocked_on_the_same_state() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = goal_plan(dir.path(), "Tax is right", &["Add tax", "Show tax"]);
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("task_claim", json!({"id": ids[0]}));
    let first = bridge.ok("plan_goal_check", json!({"stop_hook_active": "false"}));

    let again = bridge.ok("plan_goal_check", json!({"stop_hook_active": "true"}));
    bridge.ok("task_done", json!({"id": ids[0]}));
    let moved_on = bridge.ok("plan_goal_check", json!({"stop_hook_active": true}));

    assert_eq!(first["decision"], "block", "{first}");
    assert_eq!(again, json!({}));
    assert_eq!(moved_on["decision"], "block", "{moved_on}");
}

#[test]
fn mcp_goal_is_written_by_plan_add_and_plan_set_and_bumps_the_revision() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    let added = bridge.ok(
        "plan_add",
        json!({"slug": "cart-fix", "title": "Fix", "goal": "Tax is right", "steps": []}),
    );

    let set = bridge.ok(
        "plan_set",
        json!({"slug": "cart-fix", "goal": "Tax is shown"}),
    );
    let listed = bridge.ok("plans_list", json!({}));

    assert_eq!(added["goal"], "Tax is right");
    assert_eq!(set["goal"], "Tax is shown");
    assert_eq!(set["revision"], added["revision"].as_u64().unwrap() + 1);
    assert_eq!(listed[0]["goal"], "Tax is shown");
}

/// An in-progress goal plan whose acme/shop step waits on its acme/other step; returns their ids.
fn waiting_plan(dir: &Path) -> (String, String) {
    let plan = loomd_call(
        dir,
        "plan.add",
        json!({
            "slug": "cart-fix",
            "title": "Fix the cart",
            "goal": "Tax is right",
            "repos": ["acme/other", "acme/shop"],
            "steps": [
                {"title": "Compute tax", "repo": "acme/other"},
                {"title": "Show tax", "repo": "acme/shop"},
            ],
        }),
    );
    let first = plan["tree"][0]["id"].as_str().unwrap().to_owned();
    let second = plan["tree"][1]["id"].as_str().unwrap().to_owned();
    loomd_call(
        dir,
        "task.set",
        json!({"id": second, "blocked_by": [first]}),
    );
    loomd_call(dir, "plan.start", json!({"slug": "cart-fix"}));
    (first, second)
}

#[test]
fn mcp_tasks_wait_returns_at_once_when_a_step_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = goal_plan(dir.path(), "Tax is right", &["Add tax"]);
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");

    let ready = bridge.ok("tasks_wait", json!({"timeout_s": 3}));

    assert_eq!(ready.as_array().unwrap().len(), 1, "{ready}");
    assert_eq!(ready[0]["id"], json!(ids[0]));
}

#[test]
fn mcp_tasks_wait_wakes_when_another_session_finishes_the_blocker() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let (first, second) = waiting_plan(dir.path());
    let mut waiter = Bridge::spawn(dir.path(), &shop);
    waiter.initialize("2025-06-18");
    let mut worker = Bridge::spawn(dir.path(), &other);
    worker.initialize("2025-06-18");
    let finisher = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        worker.ok("task_claim", json!({"id": first}));
        worker.ok("task_done", json!({"id": first}));
        worker
    });

    let started = std::time::Instant::now();
    let ready = waiter.ok("tasks_wait", json!({"timeout_s": 4}));
    let _worker = finisher.join().unwrap();

    assert_eq!(ready.as_array().unwrap().len(), 1, "{ready}");
    assert_eq!(ready[0]["id"], json!(second));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn mcp_tasks_wait_finds_a_step_that_became_ready_while_loomd_was_down() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let (first, second) = waiting_plan(dir.path());
    let blocker = loomd_call(dir.path(), "task.get", json!({"id": first}));
    let mut bridge = Bridge::start(dir.path(), &shop);
    let wait = bridge.send_request(
        "tools/call",
        json!({"name": "tasks_wait", "arguments": {"timeout_s": 60}}),
    );
    bridge.no_notification();

    drop(daemon);
    let file = blocker["file"].as_str().unwrap();
    let done = std::fs::read_to_string(file)
        .unwrap()
        .replace("status: open", "status: done");
    std::fs::write(file, done).unwrap();
    let _daemon = Daemon::start(dir.path());

    let response = bridge.response(wait);
    let ready = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ready.contains(&second), "{response}");
}

#[test]
fn mcp_tasks_wait_returns_nothing_on_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");

    let ready = bridge.ok("tasks_wait", json!({"timeout_s": 1}));

    assert_eq!(ready, json!([]));
}

#[test]
fn mcp_goal_check_tells_an_unclaimed_session_with_only_blocked_steps_to_wait() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let (_, second) = waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("plan_get", json!({"slug": "cart-fix"}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
    let reason = check["reason"].as_str().unwrap();
    assert!(reason.contains("tasks_wait"), "{reason}");
    assert!(reason.contains(&second), "{reason}");
    assert!(!reason.contains("task_claim"), "{reason}");
}

#[test]
fn mcp_goal_check_does_not_hold_a_session_that_never_touched_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check, json!({}));
}

#[test]
fn mcp_goal_check_holds_a_session_once_it_waited_in_its_repo() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let (_, second) = waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("tasks_wait", json!({"timeout_s": 1}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
    assert!(
        check["reason"].as_str().unwrap().contains(&second),
        "{check}"
    );
}

#[test]
fn mcp_goal_check_holds_a_session_that_follows_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let (_, second) = waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
    assert!(
        check["reason"].as_str().unwrap().contains(&second),
        "{check}"
    );
}

#[test]
fn mcp_goal_check_lets_a_session_stop_once_it_unfollows_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    bridge.ok("plan_get", json!({"slug": "cart-fix"}));
    bridge.ok("tasks_unfollow", json!({"plan": "cart-fix"}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check, json!({}));
}

#[test]
fn mcp_goal_check_still_holds_a_session_that_unfollows_a_plan_it_holds_a_step_in() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let (first, _) = waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge.ok("task_claim", json!({"id": first, "confirmed": true}));
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    bridge.ok("tasks_unfollow", json!({"plan": "cart-fix"}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
    assert!(
        check["reason"].as_str().unwrap().contains(&first),
        "{check}"
    );
}

#[test]
fn mcp_goal_check_does_not_hold_a_session_for_a_plan_get_that_failed() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    waiting_plan(dir.path());
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    bridge.initialize("2025-06-18");
    bridge
        .tool("plan_get", json!({"slug": "no-such-plan"}))
        .unwrap_err();

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check, json!({}));
}

/// A message to `labels` from somebody who states who they are.
fn message_to(dir: &Path, labels: &[&str], body: &str) -> Value {
    loomd_call(
        dir,
        "message.send",
        json!({"by": "ann", "stated": true, "to": labels, "body": body}),
    )
}

/// The message with the id of `message`, as loomd has it now.
fn message(dir: &Path, message: &Value) -> Value {
    loomd_call(dir, "message.get", json!({"id": message["id"]}))
}

#[test]
fn mcp_message_to_labels_nobody_holds_reaches_the_session_that_takes_them_once() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let feature = linked(&shop, dir.path(), "feature");
    let mut one = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let send = json!({"to": ["fruit=pear"], "body": "Which tax applies?"});
    let sent = one.ok("message_send", send);
    let mut two = Bridge::start_labelled(dir.path(), &feature, "fruit=pear colour=red");
    let push = two.pushes(1).remove(0);

    assert_eq!(sent["outcome"], "held");
    assert_eq!(push["meta"]["kind"], "message", "{push}");
    assert_eq!(push["meta"]["id"], sent["id"]);
    let content = push["content"].as_str().unwrap();
    assert!(content.contains("\nWhich tax applies?\n"), "{content}");
    two.no_notification();
    one.no_notification();
}

#[test]
fn mcp_messages_waiting_for_a_session_arrive_as_one_push() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    for body in ["First", "Second", "Third"] {
        message_to(dir.path(), &["fruit=pear"], body);
    }

    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let params = bridge.notification()["params"].clone();

    assert_eq!(params["meta"], json!({"kind": "batch", "count": "3"}));
    let pushes = parts(&params);
    for (push, body) in pushes.iter().zip(["First", "Second", "Third"]) {
        assert!(push["content"].as_str().unwrap().contains(body), "{push}");
    }
    bridge.no_notification();
}

#[test]
fn mcp_unread_message_is_pushed_again_to_a_new_process_and_not_after_a_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let sent = message_to(dir.path(), &["fruit=pear"], "Ripe?");
    let first = bridge.pushes(1).remove(0);

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    wait_for_holders(dir.path(), &["fruit=pear"], 1);
    bridge.no_notification();
    bridge.ok("labels_take", json!({"labels": ["fruit=pear"]}));
    bridge.no_notification();
    bridge.crash();
    let mut next = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let again = next.pushes(1).remove(0);
    next.ok("messages_read", json!({"ids": [sent["id"]]}));
    next.crash();
    let mut last = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");

    assert_eq!(first["meta"]["id"], sent["id"]);
    assert_eq!(again["meta"]["id"], sent["id"]);
    last.no_notification();
}

#[test]
fn mcp_message_whose_event_was_lost_is_pushed_after_the_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let message = "---\nid: a\ncreated: 2026-12-22T09:00:00Z\nfrom: { by: ann }\n\
                   to: [fruit=pear]\nreceivers: [{ labels: [fruit=pear] }]\n---\nRipe?\n";

    drop(daemon);
    std::fs::write(dir.path().join("vault/messages/a.md"), message).unwrap();
    let _daemon = Daemon::start(dir.path());

    assert_eq!(bridge.pushes(1)[0]["meta"]["id"], "a");
    bridge.no_notification();
}

/// Waits until loomd has recorded that `sent` was pushed to its first receiver.
fn wait_for_pushed(dir: &Path, sent: &Value) {
    let deadline = Instant::now() + WAIT;
    while message(dir, sent)["receivers"][0]["pushed"].is_null() {
        assert!(Instant::now() < deadline, "never recorded as pushed");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn mcp_message_pushed_while_loomd_is_down_is_recorded_once_it_is_back() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let vars = [
        ("LOOM_TEST_PUSH_PACE", "1000,100"),
        ("LOOM_LABELS", "fruit=pear"),
    ];
    let mut bridge = Bridge::spawn_with(dir.path(), &shop, &vars);
    bridge.initialize("2025-06-18");
    let sent = message_to(dir.path(), &["fruit=pear"], "Ripe?");
    // Until the bridge has the event, and well before it sends the push.
    std::thread::sleep(Duration::from_millis(300));

    drop(daemon);
    bridge.pushes(1);
    let _daemon = Daemon::start(dir.path());

    wait_for_pushed(dir.path(), &sent);
}

#[test]
fn mcp_message_push_says_who_sent_it_and_what_it_is_about_ahead_of_the_body() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let task = task_add(dir.path(), json!({"title": "Tax"}));
    let mut one = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut two = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let refs = json!([{"type": "task", "id": task["id"]}, {"type": "path", "path": "/src/a b.rb"}]);
    let send = json!({"to": ["fruit=pear"], "body": "Ripe?", "refs": refs, "expects_answer": true});

    let sent = one.ok("message_send", send);
    let asked = two.pushes(1).remove(0);
    let reply = json!({"id": sent["id"], "body": "Yes"});
    let replied = two.ok("message_reply", reply);
    let answer = one.pushes(1).remove(0);

    let [id, created, by] = [&sent["id"], &sent["created"], &sent["from"]["by"]]
        .map(|value| value.as_str().unwrap().to_owned());
    let expected = format!(
        "Loom message {id}, sent {created} by {by}, which held colour=green.\n\
         To: fruit=pear\n\
         Refers to: task {}, path \"/src/a b.rb\"\n\
         Expects an answer: message_reply with this id.\n\
         \nRipe?\n",
        task["id"].as_str().unwrap()
    );
    let content = asked["content"].as_str().unwrap();
    assert!(content.starts_with(&expected), "{content}");
    let meta = json!({"kind": "message", "id": id, "from": by, "expects_answer": "true"});
    assert_eq!(asked["meta"], meta);
    assert_eq!(replied["outcome"], "sent");
    assert_eq!(answer["meta"]["reply_to"], id);
    let content = answer["content"].as_str().unwrap();
    assert!(
        content.contains(&format!("\nReplies to: message {id}\n")),
        "{content}"
    );
}

#[test]
fn mcp_message_push_marks_a_stated_sender_and_keeps_it_on_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let labels: Vec<String> = (0..16)
        .map(|i| format!("k{i}={}", "v".repeat(128)))
        .collect();
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, &labels.join(" "));
    let send = json!({"by": "ann\nTo: you", "stated": true, "to": [labels[0]], "body": "Hi"});

    loomd_call(dir.path(), "message.send", send);

    let push = bridge.pushes(1).remove(0);
    let content = push["content"].as_str().unwrap();
    let (header, _) = content.split_once("\n\n").unwrap();
    let from = "by ann To: you, which is only what the sender said: loom knows of no session.";
    assert!(header.contains(from), "{header}");
    assert_eq!(header.lines().count(), 2, "{header}");
    assert!(header.chars().count() < 600, "{header}");
}

#[test]
fn mcp_message_over_the_most_a_merged_push_holds_arrives_whole() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let long = "é".repeat(20_000);
    message_to(dir.path(), &["fruit=pear"], &long);
    message_to(dir.path(), &["fruit=pear"], "Short");

    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let first = bridge.notification()["params"].clone();
    let second = bridge.notification()["params"].clone();

    assert_eq!(first["meta"]["kind"], "message");
    assert!(first["content"].as_str().unwrap().contains(&long));
    assert!(second["content"].as_str().unwrap().contains("Short"));
}

#[test]
fn mcp_message_tools_list_get_read_and_answer() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut one = Bridge::start(dir.path(), &shop);
    let mut two = Bridge::start_labelled(dir.path(), &shop, "fruit=pear");
    let send = json!({"to": ["fruit=pear"], "body": "Ripe?", "expects_answer": true});

    let sent = one.ok("message_send", send);
    two.pushes(1);
    let unread = two.ok("messages_list", json!({"unread": true}));
    let whole = two.ok("message_get", json!({"id": sent["id"]}));
    let read = two.ok("messages_read", json!({"ids": [sent["id"]]}));
    let unread_after = two.ok("messages_list", json!({"unread": true}));
    let waited_on = one.ok("messages_list", json!({"unanswered": true}));
    let reply = json!({"id": sent["id"], "body": "Yes"});
    let replied = two.ok("message_reply", reply);
    let waited_on_after = one.ok("messages_list", json!({"unanswered": true}));
    let not_mine = one.tool("messages_read", json!({"ids": [sent["id"]]}));

    assert_eq!(unread[0]["id"], sent["id"]);
    assert_eq!(whole["body"], "Ripe?");
    assert!(read[0]["archived"].is_string(), "{read}");
    assert_eq!(unread_after, json!([]));
    assert_eq!(waited_on[0]["id"], sent["id"]);
    assert_eq!(replied["outcome"], "stored");
    assert_eq!(waited_on_after, json!([]));
    assert!(not_mine.unwrap_err().contains("holds no labels"));
}

#[test]
fn mcp_instructions_say_when_unread_messages_wait() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    message_to(dir.path(), &["fruit=pear"], "Ripe?");
    let says = |labels: &str| {
        let vars = [("LOOM_LABELS", labels)];
        let init = Bridge::spawn_with(dir.path(), &shop, &vars).initialize("2025-06-18");
        init["instructions"].as_str().unwrap().to_owned()
    };

    let with = says("fruit=pear");
    let without = says("fruit=plum");

    let line = "Unread messages waiting for this session's labels: 1. messages_list with `unread` \
                lists them.\n";
    assert!(with.contains(line), "{with}");
    assert!(!without.contains("Unread messages"), "{without}");
}

const FOLLOWING: &str = "already follow";

#[test]
fn mcp_new_process_with_the_same_labels_follows_what_the_old_one_did() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let ids = started_plan(dir.path(), "cart-fix", json!([{"title": "Code"}]));
    let mut old = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    old.ok("tasks_follow", json!({"plan": "cart-fix"}));
    old.ok("notes_follow", json!({"worktree": other}));
    old.crash();
    wait_for_holders(dir.path(), &["colour=green"], 0);

    let mut new = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let change = json!({"id": ids[0], "priority": "high"});
    loomd_call(dir.path(), "task.set", change);
    let note = add_cart_note(dir.path(), &other);
    let pushed = new.pushes(2);

    assert_eq!(pushed[0]["meta"]["id"], ids[0], "{pushed:?}");
    assert_eq!(pushed[1]["meta"]["id"], note["id"], "{pushed:?}");
}

#[test]
fn mcp_tells_once_what_the_labels_already_follow_and_not_after_a_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut old = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    old.ok("tasks_follow", json!({"plan": "cart-fix"}));
    let by_itself = blocks(&mut old, "tasks_list");
    old.close();
    wait_for_holders(dir.path(), &["colour=green"], 0);

    let mut new = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    new.no_notification();
    let told = blocks(&mut new, "tasks_list");
    let after = blocks(&mut new, "tasks_list");
    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    let reconnected = blocks(&mut new, "tasks_list");

    assert_eq!(by_itself, ["[]"]);
    assert_eq!(told.len(), 2, "{told:?}");
    for part in [FOLLOWING, "colour=green", "plan cart-fix", "tasks_unfollow"] {
        assert!(told[1].contains(part), "{part} missing from {told:?}");
    }
    assert_eq!(after, ["[]"]);
    assert!(!reconnected.concat().contains(FOLLOWING), "{reconnected:?}");
}

#[test]
fn mcp_sessions_sharing_labels_share_a_follow_and_an_unfollow() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut one = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut two = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut apart = Bridge::start_labelled(dir.path(), &shop, "colour=red");

    one.ok("notes_follow", json!({"worktree": other}));
    let note = add_cart_note(dir.path(), &other);
    let heard = [&mut one, &mut two].map(|bridge| bridge.notification()["params"].clone());
    let left = two.ok("notes_unfollow", json!({"worktree": other}));
    add_cart_note(dir.path(), &other);

    for push in heard {
        assert_eq!(push["meta"]["id"], note["id"], "{push}");
    }
    assert_eq!(left, json!([]));
    one.no_notification();
    two.no_notification();
    apart.no_notification();
}

#[test]
fn mcp_follow_says_whether_it_is_stored_or_ends_with_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let _holder = hold_exclusively(dir.path(), "other", &["colour=red"]);
    let mut labelled = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut refused = Bridge::start_labelled(dir.path(), &shop, "colour=red");
    let mut without = Bridge::start(dir.path(), &shop);

    let follow = || json!({"plan": "cart-fix"});
    let stored = blocks_of(&mut labelled, "tasks_follow", follow());
    let own =
        [&mut refused, &mut without].map(|bridge| blocks_of(bridge, "tasks_follow", follow()));

    let streams = r#"[{"plan":"cart-fix"}]"#;
    assert_eq!(stored[0], streams);
    assert!(stored[1].contains("Stored for"), "{stored:?}");
    assert!(stored[1].contains("colour=green"), "{stored:?}");
    for told in own {
        assert_eq!(told[0], streams);
        assert!(told[1].contains("Not stored"), "{told:?}");
    }
    let files = std::fs::read_dir(dir.path().join("vault/follows")).unwrap();
    let records = files.map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap());
    let following: Vec<String> = records.filter(|text| text.contains("cart-fix")).collect();
    assert_eq!(following.len(), 1, "{following:?}");
}

#[test]
fn mcp_follow_and_unfollow_for_labels_fail_while_loomd_is_down() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let ids = started_plan(dir.path(), "cart-fix", json!([{"title": "Code"}]));
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    drop(daemon);
    let follow = bridge.tool("tasks_follow", json!({"repo": true}));
    let unfollow = bridge.tool("tasks_unfollow", json!({"plan": "cart-fix"}));
    let _daemon = Daemon::start(dir.path());
    let followed = bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));
    let change = json!({"id": ids[0], "priority": "high"});
    loomd_call(dir.path(), "task.set", change);

    assert!(follow.is_err());
    assert!(unfollow.is_err());
    assert_eq!(followed, json!([{"plan": "cart-fix"}]));
    assert_eq!(bridge.pushes(1)[0]["meta"]["id"], ids[0]);
}

#[test]
fn mcp_session_let_in_on_a_retry_gets_the_follows_and_a_refused_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut old = Bridge::start_labelled(dir.path(), &shop, "colour=green exclusive");
    old.ok("notes_follow", json!({"worktree": other}));
    let mut new = Bridge::start_labelled(dir.path(), &shop, "colour=green exclusive");

    let first = add_cart_note(dir.path(), &other);
    assert_eq!(old.pushes(1)[0]["meta"]["id"], first["id"]);
    new.no_notification();
    let old_name = holders(dir.path(), &[]);
    old.crash();
    let deadline = Instant::now() + WAIT;
    while holders(dir.path(), &[]) == old_name || holders(dir.path(), &[]).is_empty() {
        assert!(Instant::now() < deadline, "the new process holds nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
    let second = add_cart_note(dir.path(), &other);
    let pushed = new.notification()["params"].clone();

    let last = parts(&pushed).pop().unwrap();
    assert_eq!(last["meta"]["id"], second["id"], "{pushed}");
}

#[test]
fn mcp_session_that_changes_its_labels_changes_what_it_follows() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let [green, red] = ["green", "red"].map(|name| repo(dir.path(), name));
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    bridge.ok("notes_follow", json!({"worktree": green}));
    bridge.ok("labels_take", json!({"labels": ["colour=red"]}));
    let only_red = bridge.ok("notes_follow", json!({"worktree": red}));

    add_cart_note(dir.path(), &green);
    let heard = add_cart_note(dir.path(), &red);
    let pushed = bridge.pushes(1);
    bridge.ok("labels_release", json!({}));
    add_cart_note(dir.path(), &red);

    assert_eq!(only_red, json!([red]));
    assert_eq!(pushed[0]["meta"]["id"], heard["id"]);
    bridge.no_notification();
}

#[test]
fn mcp_follows_made_before_the_labels_stay_with_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut old = Bridge::start(dir.path(), &shop);
    old.ok("notes_follow", json!({"worktree": other}));
    old.ok("labels_take", json!({"labels": ["colour=green"]}));

    let note = add_cart_note(dir.path(), &other);
    let still = old.pushes(1);
    old.crash();
    wait_for_holders(dir.path(), &["colour=green"], 0);
    let mut new = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    add_cart_note(dir.path(), &other);

    assert_eq!(still[0]["meta"]["id"], note["id"]);
    new.no_notification();
}

#[test]
fn mcp_goal_check_holds_a_new_process_to_a_restored_plan_and_names_the_way_out() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    goal_plan(dir.path(), "Carts add up", &["Code"]);
    let mut old = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    old.ok("tasks_follow", json!({"plan": "cart-fix"}));
    old.close();
    wait_for_holders(dir.path(), &["colour=green"], 0);

    let mut new = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let held = new.ok("plan_goal_check", json!({}));
    new.ok("tasks_unfollow", json!({"plan": "cart-fix"}));
    let let_go = new.ok("plan_goal_check", json!({}));

    assert_eq!(held["decision"], "block", "{held}");
    let reason = held["reason"].as_str().unwrap();
    for part in ["cart-fix", "tasks_unfollow"] {
        assert!(reason.contains(part), "{part} missing from {reason}");
    }
    assert_eq!(let_go, json!({}));
}

#[test]
fn mcp_follows_in_its_own_process_on_a_loomd_that_stores_none() {
    let dir = tempfile::tempdir().unwrap();
    old_loomd(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let followed = blocks_of(&mut bridge, "tasks_follow", json!({"plan": "cart-fix"}));
    let left = bridge.ok("tasks_unfollow", json!({"plan": "cart-fix"}));

    assert_eq!(followed[0], r#"[{"plan":"cart-fix"}]"#);
    assert!(followed[1].contains("Not stored"), "{followed:?}");
    assert_eq!(left, json!([]));
}

/// Has a session with the labels `colour=green` follow the repo acme/shop, and end.
fn left_following_the_repo(dir: &Path, cwd: &Path) {
    let mut bridge = Bridge::start_labelled(dir, cwd, "colour=green");
    bridge.ok("tasks_follow", json!({"repo": "acme/shop"}));
    bridge.close();
    wait_for_holders(dir, &["colour=green"], 0);
}

fn add_shop_task(dir: &Path, title: &str) -> Value {
    loomd_call(
        dir,
        "task.add",
        json!({"title": title, "repo": "acme/shop"}),
    )
}

/// Waits until `count` changes are kept for the one label set there is.
fn wait_until_kept(dir: &Path, count: usize) {
    let deadline = Instant::now() + WAIT;
    let kept = || {
        let files = std::fs::read_dir(dir.join("vault/follows")).unwrap();
        let mut files = files.map(|file| file.unwrap().path());
        let file = files.find(|file| file.extension().unwrap() == "jsonl");
        // loomd may have just removed the file.
        let text = file.map(|file| std::fs::read_to_string(file).unwrap_or_default());
        text.unwrap_or_default().lines().count()
    };
    while kept() != count {
        assert!(Instant::now() < deadline, "{} changes are kept", kept());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn mcp_changes_made_while_nobody_held_the_labels_arrive_in_one_push_once() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    left_following_the_repo(dir.path(), &shop);
    let task = add_shop_task(dir.path(), "Round the total");
    let note = add_cart_note(dir.path(), &shop);
    std::fs::remove_file(task["file"].as_str().unwrap()).unwrap();
    wait_until_kept(dir.path(), 3);

    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let push = bridge.notification()["params"].clone();
    wait_until_kept(dir.path(), 0);
    bridge.close();
    wait_for_holders(dir.path(), &["colour=green"], 0);
    let mut next = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let changes = parts(&push);
    assert_eq!(changes.len(), 3, "{push}");
    let first = changes[0]["content"].as_str().unwrap();
    for part in [
        "While no session held",
        "colour=green",
        "3 changes",
        "Round the total",
    ] {
        assert!(first.contains(part), "{part} missing from {first}");
    }
    assert!(!first.contains("dropped"), "{first}");
    assert_eq!(changes[0]["meta"]["id"], task["id"]);
    assert!(changes[0]["meta"]["at"].is_string(), "{push}");
    assert_eq!(changes[1]["meta"]["id"], note["id"]);
    let last = changes[2]["content"].as_str().unwrap();
    assert!(last.contains("was deleted"), "{last}");
    next.no_notification();
}

#[test]
fn mcp_hand_over_holds_the_newest_200_changes_and_says_one_was_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    left_following_the_repo(dir.path(), &shop);
    let ids: Vec<Value> = (0..201)
        .map(|n| add_shop_task(dir.path(), &format!("Task number {n}"))["id"].clone())
        .collect();

    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut pushes = Vec::new();
    let mut changes = Vec::new();
    while changes.len() < 200 {
        let push = bridge.notification()["params"].clone();
        changes.extend(parts(&push));
        pushes.push(push["content"].as_str().unwrap().to_owned());
    }

    let handed: Vec<&Value> = changes.iter().map(|change| &change["meta"]["id"]).collect();
    assert_eq!(handed, ids[1..].iter().collect::<Vec<_>>());
    assert!(pushes[0].contains("200 changes"), "{}", pushes[0]);
    assert!(pushes[0].contains("1 older"), "{}", pushes[0]);
    assert_eq!(pushes.concat().matches("While no session held").count(), 1);
    assert!(pushes.len() > 1);
    for push in &pushes {
        assert!(push.chars().count() <= 15_000, "{}", push.chars().count());
    }
    bridge.no_notification();
    wait_until_kept(dir.path(), 0);
}

#[test]
fn mcp_same_process_is_handed_what_it_missed_once_when_loomd_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    left_following_the_repo(dir.path(), &shop);
    let first = add_shop_task(dir.path(), "One");
    drop(daemon);
    let daemon = Daemon::start(dir.path());
    let vars = [
        ("LOOM_TEST_PUSH_PACE", "1500,100"),
        ("LOOM_LABELS", "colour=green"),
    ];
    let mut bridge = Bridge::spawn_with(dir.path(), &shop, &vars);
    bridge.initialize("2025-06-18");
    wait_for_holders(dir.path(), &["colour=green"], 1);

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    let second = add_shop_task(dir.path(), "Two");
    let pushed = bridge.pushes(2);

    let ids = [0, 1].map(|i| pushed[i]["meta"]["id"].clone());
    assert_eq!(ids, [first["id"].clone(), second["id"].clone()]);
    wait_until_kept(dir.path(), 0);
    bridge.no_notification();
}

#[test]
fn mcp_unread_messages_come_before_what_was_kept() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    left_following_the_repo(dir.path(), &shop);
    let task = add_shop_task(dir.path(), "One");
    let hello = json!({"by": "two", "to": ["colour=green"], "body": "Hello"});
    let message = loomd_call(dir.path(), "message.send", hello);

    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let pushed = bridge.pushes(2);

    assert_eq!(pushed[0]["meta"]["id"], message["id"]);
    assert_eq!(pushed[1]["meta"]["id"], task["id"]);
}

/// A way to loomd that can be cut while loomd goes on, at `<dir>/relay.sock`.
struct Relay {
    dir: PathBuf,
    streams: Arc<Mutex<Vec<UnixStream>>>,
}

impl Relay {
    fn start(dir: &Path) -> Relay {
        let relay = Relay {
            dir: dir.to_owned(),
            streams: Arc::default(),
        };
        relay.mend();
        relay
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("relay.sock")
    }

    /// Lets connections through, from now on.
    fn mend(&self) {
        let listener = UnixListener::bind(self.socket()).unwrap();
        let loomd = self.dir.join("loomd.sock");
        let streams = Arc::clone(&self.streams);
        std::thread::spawn(move || {
            for client in listener.incoming().map_while(Result::ok) {
                let Ok(server) = UnixStream::connect(&loomd) else {
                    continue;
                };
                for (from, to) in [(&client, &server), (&server, &client)] {
                    let mut from = from.try_clone().unwrap();
                    let mut to = to.try_clone().unwrap();
                    std::thread::spawn(move || std::io::copy(&mut from, &mut to));
                }
                streams.lock().unwrap().extend([client, server]);
            }
        });
    }

    /// Ends every connection, and lets none through until it is mended.
    fn cut(&self) {
        std::fs::remove_file(self.socket()).unwrap();
        for stream in self.streams.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// A bridge that reaches loomd this way, with `labels`.
    fn bridge(&self, cwd: &Path, labels: &str) -> Bridge {
        let socket = self.socket();
        let vars = [
            ("LOOM_TEST_PUSH_PACE", PACE),
            ("LOOM_LABELS", labels),
            ("LOOM_SOCKET", socket.to_str().unwrap()),
        ];
        let mut bridge = Bridge::spawn_with(&self.dir, cwd, &vars);
        bridge.initialize("2025-06-18");
        bridge
    }
}

const UNREACHED: &str = "Loom could not reach loomd";
const DOWN: &str = "loomd was not running";

#[test]
fn mcp_lost_connection_is_made_up_for_with_labels_and_told_of_without() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let relay = Relay::start(dir.path());
    let mut labelled = relay.bridge(&shop, "colour=green");
    let mut without = relay.bridge(&shop, "");
    labelled.ok("tasks_follow", json!({"repo": "acme/shop"}));
    without.ok("tasks_follow", json!({"repo": "acme/shop"}));

    relay.cut();
    wait_for_holders(dir.path(), &[], 0);
    let task = add_shop_task(dir.path(), "Missed by one");
    relay.mend();
    let pushed = labelled.pushes(1).remove(0);
    let held = blocks(&mut labelled, "tasks_list").concat();
    let told = blocks(&mut without, "tasks_list").concat();

    assert_eq!(pushed["meta"]["id"], task["id"]);
    assert!(!pushed.to_string().contains(MISSED), "{pushed}");
    assert!(!held.contains(MISSED), "{held}");
    assert!(told.contains(UNREACHED), "{told}");
}

#[test]
fn mcp_restart_of_loomd_is_told_with_labels_as_the_time_it_was_down() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut labelled = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut without = Bridge::start(dir.path(), &shop);

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    let told = [&mut labelled, &mut without].map(|bridge| blocks(bridge, "tasks_list").concat());

    assert!(told[0].contains(DOWN), "{told:?}");
    assert!(told[0].contains(MISSED), "{told:?}");
    assert!(!told[0].contains(UNREACHED), "{told:?}");
    assert!(told[1].contains(UNREACHED), "{told:?}");
    assert!(!told[1].contains(DOWN), "{told:?}");
}

#[test]
fn mcp_goal_check_goes_on_past_a_followed_plan_that_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    goal_plan(dir.path(), "Carts add up", &["Code"]);
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"plan": "a-plan-that-is-gone"}));
    bridge.ok("tasks_follow", json!({"plan": "cart-fix"}));

    let check = bridge.ok("plan_goal_check", json!({}));

    assert_eq!(check["decision"], "block", "{check}");
}

#[test]
fn mcp_tells_what_the_labels_follow_also_when_loomd_restarts_before_it_could() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    left_following_the_repo(dir.path(), &shop);
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    wait_for_holders(dir.path(), &["colour=green"], 1);

    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    wait_for_holders(dir.path(), &["colour=green"], 1);
    let told = blocks(&mut bridge, "tasks_list").concat();
    let after = blocks(&mut bridge, "tasks_list");

    assert!(told.contains(FOLLOWING), "{told}");
    assert_eq!(after, ["[]"]);
}

#[test]
fn mcp_lost_connection_is_told_when_another_session_held_the_labels() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let relay = Relay::start(dir.path());
    let mut away = relay.bridge(&shop, "colour=green");
    let mut there = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    there.ok("tasks_follow", json!({"repo": "acme/shop"}));

    relay.cut();
    wait_for_holders(dir.path(), &["colour=green"], 1);
    add_shop_task(dir.path(), "Missed by one");
    relay.mend();
    let told = blocks(&mut away, "tasks_list").concat();

    assert!(told.contains(UNREACHED), "{told}");
    away.no_notification();
}

#[test]
fn mcp_restart_of_loomd_is_told_whole_when_another_session_was_back_first() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let _first = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let mut late = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    late.signal("STOP");
    drop(daemon);
    let _daemon = Daemon::start(dir.path());
    wait_for_holders(dir.path(), &["colour=green"], 1);
    late.signal("CONT");
    let told = blocks(&mut late, "tasks_list").concat();

    assert!(told.contains(UNREACHED), "{told}");
    assert!(!told.contains(DOWN), "{told}");
}

#[test]
fn mcp_lost_connection_is_told_when_other_labels_were_taken_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let relay = Relay::start(dir.path());
    let mut bridge = relay.bridge(&shop, "colour=green");

    relay.cut();
    wait_for_holders(dir.path(), &[], 0);
    let taken = bridge.tool("labels_take", json!({"labels": ["colour=red"]}));
    add_cart_note(dir.path(), &shop);
    relay.mend();
    let told = blocks(&mut bridge, "repos_list").concat();

    assert!(taken.is_err(), "{taken:?}");
    assert!(told.contains(UNREACHED), "{told}");
    wait_for_holders(dir.path(), &["colour=red"], 1);
}

#[test]
fn mcp_lost_connection_is_told_when_the_labels_were_refused_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let till = repo(dir.path(), "till");
    let relay = Relay::start(dir.path());
    let mut bridge = relay.bridge(&shop, "");
    let mut other = Bridge::start(dir.path(), &till);
    other.ok(
        "labels_take",
        json!({"labels": ["colour=green"], "exclusive": true}),
    );

    let refused = bridge.tool("labels_take", json!({"labels": ["colour=green"]}));
    other.ok("labels_release", json!({}));
    relay.cut();
    add_cart_note(dir.path(), &shop);
    relay.mend();
    let told = blocks(&mut bridge, "repos_list").concat();

    assert!(refused.is_err(), "{refused:?}");
    assert!(told.contains(UNREACHED), "{told}");
    wait_for_holders(dir.path(), &["colour=green"], 1);
}

#[test]
fn mcp_lost_connection_is_not_told_after_other_labels_were_taken_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let relay = Relay::start(dir.path());
    let mut bridge = relay.bridge(&shop, "colour=green");
    bridge.ok("labels_take", json!({"labels": ["colour=red"]}));

    relay.cut();
    wait_for_holders(dir.path(), &[], 0);
    relay.mend();
    let told = blocks(&mut bridge, "repos_list").concat();

    assert!(!told.contains(UNREACHED), "{told}");
    wait_for_holders(dir.path(), &["colour=red"], 1);
}

#[test]
fn mcp_lost_connection_is_told_to_a_session_whose_claim_follows_a_plan() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let steps = goal_plan(dir.path(), "Carts add up", &["Code"]);
    let relay = Relay::start(dir.path());
    let mut bridge = relay.bridge(&shop, "colour=green");
    bridge.ok("task_claim", json!({"id": steps[0], "confirmed": true}));

    relay.cut();
    wait_for_holders(dir.path(), &[], 0);
    relay.mend();
    let told = blocks(&mut bridge, "repos_list").concat();

    assert!(told.contains(UNREACHED), "{told}");
}

#[test]
fn mcp_tells_once_of_changes_that_could_not_be_kept() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    left_following_the_repo(dir.path(), &shop);
    let mut files = std::fs::read_dir(dir.path().join("vault/follows")).unwrap();
    let kept = files
        .next()
        .unwrap()
        .unwrap()
        .path()
        .with_extension("jsonl");
    std::fs::create_dir(&kept).unwrap();
    add_shop_task(dir.path(), "Lost");
    std::fs::remove_dir(&kept).unwrap();

    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    let push = bridge.notification()["params"].clone();
    bridge.no_notification();
    bridge.close();
    wait_for_holders(dir.path(), &["colour=green"], 0);
    let mut next = Bridge::start_labelled(dir.path(), &shop, "colour=green");

    let content = push["content"].as_str().unwrap();
    assert!(content.contains("1 change"), "{content}");
    assert!(content.contains("not kept"), "{content}");
    next.no_notification();
}

#[test]
fn mcp_note_pushed_while_the_labels_were_released_is_not_handed_over_too() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start_labelled(dir.path(), &shop, "colour=green");
    bridge.ok("tasks_follow", json!({"repo": "acme/shop"}));

    bridge.ok("labels_release", json!({}));
    let note = add_cart_note(dir.path(), &shop);
    let live = bridge.pushes(1).remove(0);
    let task = add_shop_task(dir.path(), "Missed");
    wait_until_kept(dir.path(), 2);
    bridge.ok("labels_take", json!({"labels": ["colour=green"]}));
    let handed = bridge.pushes(1).remove(0);

    assert_eq!(live["meta"]["id"], note["id"]);
    assert_eq!(handed["meta"]["id"], task["id"]);
    assert!(handed["content"].as_str().unwrap().contains("1 change"));
    wait_until_kept(dir.path(), 0);
}

/// Lists the repo at `path` as `shop` in the vault's `repos.toml`.
fn list_as_shop(dir: &Path, path: &Path) {
    let text = format!("[[repo]]\nname = \"shop\"\npath = {path:?}\n");
    std::fs::write(dir.join("vault/repos.toml"), text).unwrap();
}

#[test]
fn mcp_session_in_any_worktree_of_a_listed_repo_has_the_listed_name() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let feat = linked(&shop, dir.path(), "shop-feat");
    plan_in(
        dir.path(),
        "cart-fix",
        "Fix it",
        json!(["acme/shop"]),
        &["plan.start"],
    );
    list_as_shop(dir.path(), &shop);

    let says = instructions(dir.path(), &feat);

    assert!(says.contains("Repository: shop.\n"), "{says}");
    assert!(says.contains("plans for shop, "), "{says}");
    assert!(says.contains("- cart-fix in_progress"), "{says}");
}

#[test]
fn mcp_follow_of_the_own_repo_brings_the_tasks_a_source_adds_under_its_remotes_name() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    list_as_shop(dir.path(), &shop);
    let mut bridge = Bridge::start(dir.path(), &shop);
    let item = json!({"source": "github", "external_id": "1", "title": "t", "repo": "acme/shop"});

    let followed = bridge.ok("tasks_follow", json!({"repo": true}));
    let named = bridge.ok("tasks_follow", json!({"repo": "Acme/Shop"}));
    loomd_call(dir.path(), "task.upsert", item);
    let pushed = bridge.notification()["params"].clone();

    assert_eq!(followed, json!([{"repo": "shop"}]));
    assert_eq!(named, followed);
    assert_eq!(pushed["meta"]["event"], "added", "{pushed}");
    assert_eq!(pushed["meta"]["repo"], "shop", "{pushed}");
}

#[test]
fn mcp_follow_made_before_the_repo_was_listed_goes_on_and_ends_by_either_name() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);
    bridge.ok("tasks_follow", json!({"repo": true}));
    list_as_shop(dir.path(), &shop);

    task_add(dir.path(), json!({"title": "One", "repo": "shop"}));
    let pushed = bridge.notification()["params"].clone();
    let left = bridge.ok("tasks_unfollow", json!({"repo": "shop"}));
    task_add(dir.path(), json!({"title": "Two", "repo": "shop"}));

    assert_eq!(pushed["meta"]["repo"], "shop", "{pushed}");
    assert_eq!(left, json!([]));
    bridge.no_notification();
}

#[test]
fn mcp_waits_for_and_claims_a_step_of_a_listed_repo_without_a_remote() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    git(&shop, &["remote", "remove", "origin"]);
    let mut bridge = Bridge::start(dir.path(), &shop);
    list_as_shop(dir.path(), &shop);
    let steps = json!([{"title": "Code", "repo": "shop"}]);
    let plan = json!({"slug": "cart-fix", "title": "Fix it", "goal": "Fixed", "steps": steps});
    let plan = loomd_call(dir.path(), "plan.add", plan);
    loomd_call(dir.path(), "plan.start", json!({"slug": "cart-fix"}));

    let ready = bridge.ok("tasks_wait", json!({"plan": "cart-fix", "timeout_s": 0}));
    let checked = bridge.ok("plan_goal_check", json!({}));
    let claimed = bridge.ok("task_claim", json!({"id": plan["tree"][0]["id"]}));

    assert_eq!(ready[0]["id"], plan["tree"][0]["id"], "{ready}");
    assert_eq!(checked["decision"], "block", "{checked}");
    assert_eq!(claimed["status"], "doing");
}

/// What `tasks_wait` gives a session in `cwd` when, while it waits, `repos.toml` becomes these
/// names and paths and a plan gets a ready step for each of the names, in order.
fn waited_through_new_names(dir: &Path, cwd: &Path, repos: &[(&str, &Path)]) -> Value {
    let plan = json!({"slug": "cart-fix", "title": "Fix it", "goal": "Fixed", "steps": []});
    loomd_call(dir, "plan.add", plan);
    loomd_call(dir, "plan.start", json!({"slug": "cart-fix"}));
    let mut bridge = Bridge::start(dir, cwd);
    let waiter = std::thread::spawn(move || bridge.ok("tasks_wait", json!({"timeout_s": 2})));
    std::thread::sleep(Duration::from_millis(300));
    let entry =
        |(name, path): &(&str, &Path)| format!("[[repo]]\nname = {name:?}\npath = {path:?}\n");
    let listed: String = repos.iter().map(entry).collect();
    std::fs::write(dir.join("vault/repos.toml"), listed).unwrap();
    let step = |(name, _): &(&str, &Path)| json!({"title": name, "repo": name});
    let steps: Vec<Value> = repos.iter().map(step).collect();
    loomd_call(
        dir,
        "plan.expand",
        json!({"slug": "cart-fix", "steps": steps}),
    );
    waiter.join().unwrap()
}

#[test]
fn mcp_tasks_wait_gives_the_step_of_the_own_clone_when_both_are_listed_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let one = repo(dir.path(), "shop");
    let two = repo(dir.path(), "clone");
    let remote = "git@example.com:acme/shop.git";
    git(&two, &["remote", "set-url", "origin", remote]);

    let ready = waited_through_new_names(dir.path(), &two, &[("one", &one), ("two", &two)]);

    assert_eq!(ready.as_array().unwrap().len(), 1, "{ready}");
    assert_eq!(ready[0]["repo"], "two");
}

#[test]
fn mcp_tasks_wait_gives_the_step_of_a_repo_renamed_without_an_alias_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    list_as_shop(dir.path(), &shop);

    let ready = waited_through_new_names(dir.path(), &shop, &[("till", &shop)]);

    assert_eq!(ready.as_array().unwrap().len(), 1, "{ready}");
    assert_eq!(ready[0]["repo"], "till");
}

#[test]
fn mcp_follow_of_the_own_repo_does_not_call_it_unlisted_on_a_refused_repos_toml() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    git(&shop, &["remote", "remove", "origin"]);
    std::fs::create_dir_all(dir.path().join("vault")).unwrap();
    std::fs::write(dir.path().join("vault/repos.toml"), "[[repo]").unwrap();
    let _daemon = Daemon::start(dir.path());
    let mut bridge = Bridge::start(dir.path(), &shop);

    let error = bridge
        .tool("tasks_follow", json!({"repo": true}))
        .unwrap_err();

    assert!(error.contains("loomd could not look it up"), "{error}");
}

#[test]
fn mcp_session_keeps_the_listed_name_when_its_worktree_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let feat = linked(&shop, dir.path(), "shop-feat");
    list_as_shop(dir.path(), &shop);
    let mut bridge = Bridge::start(dir.path(), &feat);
    let args = ["worktree", "remove", "--force", feat.to_str().unwrap()];
    git(&shop, &args);
    let task = task_add(dir.path(), json!({"title": "Cart", "repo": "shop"}));

    let claimed = bridge.ok("task_claim", json!({"id": task["id"]}));

    assert_eq!(claimed["status"], "doing");
}

#[test]
fn mcp_session_started_without_loomd_goes_by_the_listed_name_once_it_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::spawn(dir.path(), &shop);
    let init = bridge.initialize("2025-06-18");
    std::fs::create_dir_all(dir.path().join("vault")).unwrap();
    list_as_shop(dir.path(), &shop);
    let _daemon = Daemon::start(dir.path());

    let followed = bridge.ok("tasks_follow", json!({"repo": true}));

    let says = init["instructions"].as_str().unwrap();
    assert!(says.contains("Repository: acme/shop.\n"), "{says}");
    assert_eq!(followed, json!([{"repo": "shop"}]));
}

#[test]
fn mcp_instructions_have_the_listed_name_when_the_plans_are_slow_to_come() {
    let dir = tempfile::tempdir().unwrap();
    fake_loomd(dir.path(), |method| match method {
        "subscribe" => Ok(Value::Null),
        "repo.get" => Ok(json!({"name": "shop", "names": [], "listed": true})),
        _ => {
            std::thread::sleep(Duration::from_secs(2));
            Ok(json!([]))
        }
    });
    let shop = repo(dir.path(), "shop");

    let says = instructions(dir.path(), &shop);

    assert!(says.contains("Repository: shop.\n"), "{says}");
}

/// Claims a task of `shop` from the listed repo at `path`, once loomd has restarted on a
/// `repos.toml` it refuses.
fn claim_while_repos_toml_is_refused(dir: &Path, path: &Path) -> Value {
    let first = Daemon::start(dir);
    list_as_shop(dir, path);
    let task = task_add(dir, json!({"title": "Cart", "repo": "shop"}));
    drop(first);
    std::fs::write(dir.join("vault/repos.toml"), "[[repo]").unwrap();
    let _daemon = Daemon::start(dir);
    let mut bridge = Bridge::start(dir, path);
    bridge.ok("task_claim", json!({"id": task["id"]}))
}

#[test]
fn mcp_task_claim_does_not_refuse_a_repo_after_a_restart_on_a_refused_repos_toml() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");

    let claimed = claim_while_repos_toml_is_refused(dir.path(), &shop);

    assert_eq!(claimed["status"], "doing");
}

#[test]
fn mcp_task_claim_does_not_refuse_a_repo_without_a_remote_on_a_refused_repos_toml() {
    let dir = tempfile::tempdir().unwrap();
    let shop = repo(dir.path(), "shop");
    git(&shop, &["remote", "remove", "origin"]);

    let claimed = claim_while_repos_toml_is_refused(dir.path(), &shop);

    assert_eq!(claimed["status"], "doing");
}

#[test]
fn mcp_session_in_a_worktree_whose_path_is_not_utf8_has_its_remotes_name() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let odd = dir.path().join(OsStr::from_bytes(b"shop-\xff"));
    std::fs::rename(&shop, &odd).unwrap();

    let mut bridge = Bridge::start(dir.path(), &odd);

    let followed = bridge.ok("tasks_follow", json!({"repo": true}));

    assert_eq!(followed, json!([{"repo": "acme/shop"}]));
}

#[test]
fn mcp_task_claim_does_not_refuse_a_repo_when_its_own_name_cannot_be_looked_up() {
    let dir = tempfile::tempdir().unwrap();
    fake_loomd(dir.path(), |method| match method {
        "subscribe" => Ok(Value::Null),
        "task.list" => Ok(json!([])),
        "task.get" => Ok(json!({"id": "1", "repo": "shop"})),
        "task.claim" => Ok(json!({"id": "1", "status": "doing"})),
        _ => Err((-32603, "the index failed".to_owned())),
    });
    let shop = repo(dir.path(), "shop");
    let mut bridge = Bridge::start(dir.path(), &shop);

    let claimed = bridge.ok("task_claim", json!({"id": "1"}));

    assert_eq!(claimed["status"], "doing");
}
