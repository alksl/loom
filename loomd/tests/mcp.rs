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
    stdin: ChildStdin,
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
            stdin,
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

/// A repo `<dir>/<name>` with `lib/cart.rb` committed as "Add the cart".
fn repo(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.join("lib")).unwrap();
    let path = path.canonicalize().unwrap();
    git(&path, &["init", "-q", "-b", "feat"]);
    std::fs::write(path.join("lib/cart.rb"), CART).unwrap();
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "-m", "Add the cart"]);
    path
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
        "note_get",
        "note_reply",
        "note_set_status",
        "notes_follow",
        "notes_list",
        "notes_refresh",
        "notes_unfollow",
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
