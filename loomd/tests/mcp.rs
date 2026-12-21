//! Drives `loom mcp` over stdio the way Claude Code does, against the real `loomd` on a temp
//! socket and vault, with a temp git repo as the bridge's cwd.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);
/// Long enough for a stray notification to arrive if the bridge were going to send one.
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

/// `loom mcp` in `cwd`, finding loomd at `<dir>/loomd.sock`.
struct Bridge {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
    next_id: u64,
}

impl Bridge {
    /// Spawned and initialized the way Claude Code does it today.
    fn start(dir: &Path, cwd: &Path) -> Bridge {
        let mut bridge = Bridge::spawn(dir, cwd);
        bridge.initialize("2025-06-18");
        bridge
    }

    /// Spawned, with no handshake yet.
    fn spawn(dir: &Path, cwd: &Path) -> Bridge {
        let mut child = Command::new(env!("CARGO_BIN_EXE_loom"))
            .arg("mcp")
            .current_dir(cwd)
            .env("LOOM_SOCKET", dir.join("loomd.sock"))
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
            next_id: 0,
        }
    }

    /// The `initialize` result for `version`, after checking the bridge offers tools and the
    /// channel, and sending `initialized`.
    fn initialize(&mut self, version: &str) -> Value {
        let init = self.request(
            "initialize",
            json!({"protocolVersion": version, "capabilities": {},
                   "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert_eq!(
            init["result"]["capabilities"]["experimental"]["claude/channel"],
            json!({}),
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

    /// The response to a request, failing on any notification that arrives first.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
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

    fn notification(&mut self) -> Value {
        let message = self.lines.recv_timeout(WAIT).expect("no notification");
        assert!(message.get("id").is_none(), "not a notification: {message}");
        message
    }

    /// Closes stdin, as Claude Code does when the session ends, and waits for a clean exit.
    fn close(&mut self) {
        self.stdin = None;
        self.wait_for_exit();
    }

    /// Sends `signal` by name, as Claude Code may stop a server, and waits for a clean exit.
    fn kill(&mut self, signal: &str) {
        let pid = self.child.id().to_string();
        let status = Command::new("kill")
            .args(["-s", signal, &pid])
            .status()
            .unwrap();
        assert!(status.success(), "kill -s {signal} {pid}");
        self.wait_for_exit();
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
        if let Ok(message) = self.lines.recv_timeout(QUIET) {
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
fn mcp_sends_one_channel_notification_for_a_note_added_in_its_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = Daemon::start(dir.path());
    let shop = repo(dir.path(), "shop");
    let other = repo(dir.path(), "other");
    let mut bridge = Bridge::start(dir.path(), &shop.join("lib"));

    add_cart_note(dir.path(), &other);
    bridge.no_notification();
    let note = add_cart_note(dir.path(), &shop);

    let notification = bridge.notification();
    assert_eq!(notification["method"], "notifications/claude/channel");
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
fn mcp_negotiates_the_newest_handshake_version_and_still_sends_the_channel() {
    for requested in ["2026-07-28", "2025-11-25"] {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = Daemon::start(dir.path());
        let shop = repo(dir.path(), "shop");
        let mut bridge = Bridge::spawn(dir.path(), &shop);

        let init = bridge.initialize(requested);

        assert_eq!(init["protocolVersion"], "2025-11-25", "{requested}: {init}");
        let note = add_cart_note(dir.path(), &shop);
        let notification = bridge.notification();
        assert_eq!(notification["method"], "notifications/claude/channel");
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
    let changed = dispatcher.notification()["params"].clone();
    let unblocked = dispatcher.notification()["params"].clone();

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
    let changed = session.notification()["params"].clone();
    let unblocked = session.notification()["params"].clone();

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
    let overview = follower.notification()["params"].clone();
    let steps = follower.notification()["params"].clone();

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
    assert_eq!(notification["method"], "notifications/claude/channel");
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
    assert_eq!(dispatcher.notification()["params"]["meta"]["id"], contract);
    let unblocked = dispatcher.notification()["params"].clone();
    assert_eq!(unblocked["meta"]["event"], "unblocked", "{unblocked}");
    let content = unblocked["content"].as_str().unwrap();
    assert!(
        content.contains(claimed["claimed_by"].as_str().unwrap()),
        "{content}"
    );
    dispatcher.no_notification();
    worker.ok("task_done", json!({"id": code}));
    assert_eq!(dispatcher.notification()["params"]["meta"]["id"], code);
    let params = dispatcher.notification()["params"].clone();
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
