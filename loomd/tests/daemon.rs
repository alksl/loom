//! Runs the real `loomd` on a temp socket, vault and database, and talks to it the way nvim and
//! `loom mcp` will: NDJSON JSON-RPC 2.0 over the unix socket.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);
/// Long enough for a duplicate event to arrive if loomd were going to send one.
const QUIET: Duration = Duration::from_millis(400);

struct Daemon {
    child: Child,
    dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Daemon {
    fn start() -> Daemon {
        Daemon::start_with(|_| {})
    }

    /// Starts loomd after `setup` has had a chance to put files in the vault.
    fn start_with(setup: impl FnOnce(&Path)) -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        setup(&vault);
        let socket = dir.path().join("run/loomd.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_loomd"))
            .arg("--socket")
            .arg(&socket)
            .arg("--vault")
            .arg(&vault)
            .arg("--db")
            .arg(dir.path().join("index.db"))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut daemon = Daemon { child, dir, socket };
        daemon.wait_for_socket();
        daemon
    }

    fn wait_for_socket(&mut self) {
        let deadline = Instant::now() + WAIT;
        while UnixStream::connect(&self.socket).is_err() {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("loomd exited with {status}: {}", self.stderr());
            }
            assert!(Instant::now() < deadline, "loomd never bound its socket");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn vault(&self) -> PathBuf {
        self.dir.path().join("vault")
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket)
    }

    /// Stops loomd and returns everything it logged.
    fn stderr(&mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut out = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            std::io::Read::read_to_string(&mut stderr, &mut out).unwrap();
        }
        out
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Client {
    writer: UnixStream,
    lines: mpsc::Receiver<Value>,
    events: VecDeque<Value>,
    next_id: u64,
}

impl Client {
    fn connect(socket: &Path) -> Client {
        let writer = UnixStream::connect(socket).unwrap();
        let reader = BufReader::new(writer.try_clone().unwrap());
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in reader.lines() {
                let Ok(line) = line else { return };
                let value = serde_json::from_str(&line).expect("loomd writes one JSON per line");
                if tx.send(value).is_err() {
                    return;
                }
            }
        });
        Client {
            writer,
            lines,
            events: VecDeque::new(),
            next_id: 0,
        }
    }

    fn send_line(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).unwrap();
        self.writer.write_all(b"\n").unwrap();
    }

    /// The response to the request with `id`, keeping any events that arrive first.
    fn response(&mut self, id: &Value) -> Value {
        loop {
            let message = self
                .lines
                .recv_timeout(WAIT)
                .expect("no response from loomd");
            if message.get("id") == Some(id) {
                assert_eq!(message["jsonrpc"], "2.0", "{message}");
                return message;
            }
            assert!(message.get("method").is_some(), "stray message: {message}");
            self.events.push_back(message);
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next_id += 1;
        let id = json!(self.next_id);
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_line(&request.to_string());
        let mut response = self.response(&id);
        match response.get_mut("error") {
            Some(error) => Err(error.take()),
            None => Ok(response["result"].take()),
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method} failed: {e}"))
    }

    fn error_code(&mut self, method: &str, params: Value) -> i64 {
        match self.call(method, params) {
            Ok(result) => panic!("{method} succeeded: {result}"),
            Err(error) => error["code"].as_i64().unwrap(),
        }
    }

    fn event(&mut self) -> Value {
        if let Some(event) = self.events.pop_front() {
            return event;
        }
        let event = self.lines.recv_timeout(WAIT).expect("no event from loomd");
        assert_eq!(event["jsonrpc"], "2.0", "{event}");
        assert!(event.get("id").is_none(), "not an event: {event}");
        event
    }

    fn no_event(&mut self) {
        if let Some(event) = self.events.pop_front() {
            panic!("unexpected event: {event}");
        }
        if let Ok(event) = self.lines.recv_timeout(QUIET) {
            panic!("unexpected event: {event}");
        }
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

const CART: &str = "class Cart\n  def total\n    items.sum(&:price)\n  end\nend\n";

/// A repo on branch `feat` whose origin is `git@example.com:acme/<name>.git`, with one commit.
struct Repo {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.join("lib")).unwrap();
        let path = path.canonicalize().unwrap();
        git(&path, &["init", "-q", "-b", "feat"]);
        let remote = format!("git@example.com:acme/{name}.git");
        git(&path, &["remote", "add", "origin", &remote]);
        std::fs::write(path.join("lib/cart.rb"), CART).unwrap();
        std::fs::write(path.join("lib/tax.rb"), "TAX = 0.25\n").unwrap();
        git(&path, &["add", "-A"]);
        git(
            &path,
            &["commit", "-q", "-m", "Add the cart\n\nAnd the tax."],
        );
        Repo { _dir: dir, path }
    }

    fn worktree(&self) -> String {
        self.path.to_str().unwrap().to_owned()
    }

    fn head(&self) -> String {
        git(&self.path, &["rev-parse", "HEAD"])
    }
}

fn cart_anchor() -> Value {
    json!({"type": "range", "path": "lib/cart.rb", "start": 3, "end": 3,
           "snippet": "    items.sum(&:price)\n"})
}

fn tax_anchor() -> Value {
    json!({"type": "range", "path": "lib/tax.rb", "start": 1, "end": 1, "snippet": "TAX = 0.25\n"})
}

fn add(client: &mut Client, repo: &Repo, anchor: Value) -> Value {
    client.ok(
        "note.add",
        json!({"worktree": repo.worktree(), "anchor": anchor, "body": "Discount is lost.\n"}),
    )
}

/// The text of a note file as nvim might have written it.
fn note_text(id: &str, worktree: &str) -> String {
    format!(
        "---\nid: {id}\nkind: review\ncreated: 2026-11-14T10:02:00Z\n\
         repo: {{ remote: git@example.com:acme/shop.git, worktree: {worktree}, branch: feat }}\n\
         anchor: {{ type: message, rev: abc1234, state: ok, snippet: cart }}\n\
         status: open\n---\nWritten by hand.\n"
    )
}

fn file(note: &Value) -> PathBuf {
    PathBuf::from(note["file"].as_str().unwrap())
}

#[test]
fn daemon_add_fills_in_the_note_and_list_and_get_find_it() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();

    let note = client.ok(
        "note.add",
        json!({"worktree": repo.path.join("lib"), "anchor": cart_anchor(), "body": "Lost.\n"}),
    );

    let id = note["id"].as_str().unwrap();
    assert_eq!(id.len(), 26, "not a ULID: {id}");
    assert_eq!(
        file(&note),
        daemon.vault().join(format!("notes/acme-shop/{id}.md"))
    );
    assert!(file(&note).is_file());
    let created = note["created"].as_str().unwrap();
    assert!(created.len() == 20 && created.ends_with('Z'), "{created}");
    assert_eq!(
        note,
        json!({
            "id": id,
            "file": note["file"],
            "kind": "review",
            "created": created,
            "repo": {"remote": "git@example.com:acme/shop.git", "worktree": repo.worktree(),
                     "branch": "feat"},
            "anchor": {"type": "range", "path": "lib/cart.rb", "start": 3, "end": 3,
                       "state": "ok", "snippet": "    items.sum(&:price)\n"},
            "status": "open",
            "replies": [],
            "body": "Lost.\n",
        })
    );

    let entry = json!({"id": id, "file": note["file"], "worktree": repo.worktree(),
                       "path": "lib/cart.rb", "start": 3, "end": 3, "state": "ok",
                       "status": "open"});
    assert_eq!(client.ok("note.list", json!({})), json!([entry]));
    let shop = json!({"worktree": repo.worktree(), "path": "lib/cart.rb", "status": "open"});
    assert_eq!(client.ok("note.list", shop), json!([entry]));
    assert_eq!(
        client.ok("note.list", json!({"status": "addressed"})),
        json!([])
    );
    assert_eq!(
        client.ok("note.list", json!({"path": "lib/tax.rb"})),
        json!([])
    );
    assert_eq!(client.ok("note.get", json!({"id": id})), note);
}

#[test]
fn daemon_add_records_the_subject_of_a_pinned_rev() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();

    let note = add(
        &mut client,
        &repo,
        json!({"type": "file", "path": "lib/cart.rb", "rev": repo.head()}),
    );

    assert_eq!(
        note["anchor"],
        json!({"type": "file", "path": "lib/cart.rb", "rev": repo.head(),
               "subject": "Add the cart", "state": "ok"})
    );
}

#[test]
fn daemon_reply_and_set_status_rewrite_only_the_owned_fields() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let note = add(&mut client, &repo, cart_anchor());
    let id = &note["id"];

    let replied = client.ok(
        "note.reply",
        json!({"id": id, "author": "claude", "body": "Staged a fixup."}),
    );
    let addressed = client.ok("note.set_status", json!({"id": id, "status": "addressed"}));

    let reply = &replied["replies"][0];
    assert_eq!(
        (&reply["author"], &reply["body"]),
        (&json!("claude"), &json!("Staged a fixup."))
    );
    let at = reply["at"].as_str().unwrap();
    assert!(
        at.len() == 20 && at.as_bytes()[10] == b'T' && at.ends_with('Z'),
        "{at}"
    );
    assert_eq!(addressed["status"], "addressed");
    assert_eq!(addressed["replies"], replied["replies"]);
    assert_eq!(addressed["body"], note["body"]);
    assert_eq!(client.ok("note.get", json!({"id": id})), addressed);
    let listed = client.ok("note.list", json!({"status": "addressed"}));
    assert_eq!(listed[0]["id"], *id);
}

#[test]
fn daemon_rm_deletes_the_note_file() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let note = add(&mut client, &repo, cart_anchor());

    assert_eq!(client.ok("note.rm", json!({"id": note["id"]})), Value::Null);

    assert!(!file(&note).exists());
    assert_eq!(client.ok("note.list", json!({})), json!([]));
    assert_eq!(
        client.error_code("note.get", json!({"id": note["id"]})),
        -32001
    );
}

#[test]
fn daemon_get_of_a_duplicated_id_names_both_files() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("notes/acme-shop")).unwrap();
        for name in ["a", "b"] {
            let text = note_text("01DUPLICATE", "/src/shop");
            std::fs::write(vault.join(format!("notes/acme-shop/{name}.md")), text).unwrap();
        }
    });
    let mut client = daemon.client();

    let error = client
        .call("note.get", json!({"id": "01DUPLICATE"}))
        .unwrap_err();

    assert_eq!(error["code"], -32002);
    let message = error["message"].as_str().unwrap();
    for name in ["a.md", "b.md"] {
        let path = daemon.vault().join("notes/acme-shop").join(name);
        assert!(message.contains(path.to_str().unwrap()), "{message}");
    }
}

#[test]
fn daemon_refresh_rewrites_and_announces_only_anchors_that_moved() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let cart = add(&mut client, &repo, cart_anchor());
    add(&mut client, &repo, tax_anchor());
    let mut watcher = daemon.client();
    watcher.ok("subscribe", json!({}));
    std::fs::write(repo.path.join("lib/cart.rb"), format!("# frozen\n{CART}")).unwrap();

    let result = client.ok("note.refresh", json!({"worktree": repo.worktree()}));

    let changed = result["changed"].as_array().unwrap();
    assert_eq!(changed.len(), 1, "{result}");
    assert_eq!(changed[0]["id"], cart["id"]);
    assert_eq!(
        (&changed[0]["anchor"]["start"], &changed[0]["anchor"]["end"]),
        (&json!(4), &json!(4))
    );
    assert_eq!(result["failed"], json!([]));
    assert_eq!(
        client.ok("note.get", json!({"id": cart["id"]}))["anchor"]["start"],
        4
    );
    let event = watcher.event();
    assert_eq!(event["method"], "note.changed");
    assert_eq!(event["params"]["id"], cart["id"]);
    watcher.no_event();
}

#[test]
fn daemon_events_reach_only_subscribers_whose_cwd_is_in_the_worktree() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let blog = Repo::new("blog");
    let mut in_shop = daemon.client();
    in_shop.ok("subscribe", json!({"cwd": shop.path.join("lib")}));
    let mut in_blog = daemon.client();
    in_blog.ok("subscribe", json!({"cwd": blog.path}));
    let mut everywhere = daemon.client();
    everywhere.ok("subscribe", json!({}));
    let mut client = daemon.client();

    let note = add(&mut client, &shop, cart_anchor());

    for subscriber in [&mut in_shop, &mut everywhere] {
        let event = subscriber.event();
        assert_eq!(event["method"], "note.added");
        assert_eq!(event["params"], note);
    }
    in_blog.no_event();

    client.ok(
        "note.reply",
        json!({"id": note["id"], "author": "claude", "body": "Done."}),
    );

    let changed = json!({"id": note["id"], "file": note["file"], "worktree": shop.worktree()});
    for subscriber in [&mut in_shop, &mut everywhere] {
        let event = subscriber.event();
        assert_eq!(event["method"], "note.changed");
        assert_eq!(event["params"], changed);
        subscriber.no_event();
    }
    in_blog.no_event();
}

#[test]
fn daemon_watcher_sees_an_in_place_save() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let note = add(&mut client, &repo, cart_anchor());
    client.ok("subscribe", json!({}));

    // backupcopy=yes: truncate the file and write the new content into the same inode.
    let text = std::fs::read_to_string(file(&note)).unwrap();
    let saved = text.replace("status: open", "status: addressed");
    let mut out = std::fs::File::options()
        .write(true)
        .truncate(true)
        .open(file(&note))
        .unwrap();
    out.write_all(saved.as_bytes()).unwrap();
    drop(out);

    let event = client.event();
    assert_eq!(event["method"], "note.changed");
    assert_eq!(event["params"]["id"], note["id"]);
    client.no_event();
    assert_eq!(
        client.ok("note.get", json!({"id": note["id"]}))["status"],
        "addressed"
    );
}

#[test]
fn daemon_watcher_sees_a_save_written_beside_the_note_and_renamed_over_it() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let note = add(&mut client, &repo, cart_anchor());
    client.ok("subscribe", json!({}));

    // backupcopy=no: write a new file, then rename it over the note.
    let text = std::fs::read_to_string(file(&note)).unwrap();
    let new_file = file(&note).with_extension("md.new");
    std::fs::write(
        &new_file,
        text.replace("Discount is lost.", "Discount is lost twice."),
    )
    .unwrap();
    std::fs::rename(&new_file, file(&note)).unwrap();

    let event = client.event();
    assert_eq!(event["method"], "note.changed");
    assert_eq!(event["params"]["id"], note["id"]);
    client.no_event();
    let body = client.ok("note.get", json!({"id": note["id"]}))["body"].clone();
    assert_eq!(body, "Discount is lost twice.\n");
}

#[test]
fn daemon_watcher_treats_a_delete_outside_loomd_as_rm() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let note = add(&mut client, &repo, cart_anchor());
    client.ok("subscribe", json!({}));

    std::fs::remove_file(file(&note)).unwrap();

    let event = client.event();
    assert_eq!(event["method"], "note.changed");
    assert_eq!(
        event["params"],
        json!({"id": note["id"], "file": note["file"], "worktree": repo.worktree(),
               "deleted": true})
    );
    client.no_event();
    assert_eq!(client.ok("note.list", json!({})), json!([]));
}

#[test]
fn daemon_watcher_announces_a_note_file_created_outside_loomd() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    client.ok("subscribe", json!({}));
    let dir = daemon.vault().join("notes/acme-shop");
    std::fs::create_dir_all(&dir).unwrap();

    std::fs::write(dir.join("01HAND.md"), note_text("01HAND", "/src/shop")).unwrap();

    let event = client.event();
    assert_eq!(event["method"], "note.added");
    assert_eq!(event["params"]["id"], "01HAND");
    assert_eq!(event["params"]["body"], "Written by hand.\n");
    assert_eq!(
        event["params"]["file"],
        dir.join("01HAND.md").to_str().unwrap()
    );
    client.no_event();
    assert_eq!(client.ok("note.list", json!({}))[0]["id"], "01HAND");
}

#[test]
fn daemon_start_indexes_the_vault_and_logs_notes_it_skipped() {
    let mut daemon = Daemon::start_with(|vault| {
        let dir = vault.join("notes/acme-shop");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("good.md"), note_text("01GOOD", "/src/shop")).unwrap();
        std::fs::write(dir.join("broken.md"), "no frontmatter\n").unwrap();
    });
    let mut client = daemon.client();

    let listed = client.ok("note.list", json!({}));

    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["id"], "01GOOD");
    let broken = daemon.vault().join("notes/acme-shop/broken.md");
    let log = daemon.stderr();
    assert!(log.contains(broken.to_str().unwrap()), "{log}");
}

#[test]
fn daemon_index_rebuild_counts_the_notes_it_indexed_and_skipped() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    add(&mut client, &repo, cart_anchor());
    let dir = daemon.vault().join("notes/acme-shop");
    std::fs::write(dir.join("broken.md"), "no frontmatter\n").unwrap();

    let report = client.ok("index.rebuild", json!({}));

    assert_eq!(report, json!({"indexed": 1, "skipped": 1}));
    assert_eq!(
        client.ok("note.list", json!({})).as_array().unwrap().len(),
        1
    );
}

#[test]
fn daemon_errors_carry_json_rpc_codes() {
    let daemon = Daemon::start();
    let outside = tempfile::tempdir().unwrap();
    let mut client = daemon.client();

    client.send_line("{not json");
    assert_eq!(client.response(&Value::Null)["error"]["code"], -32700);
    client.send_line(r#"{"jsonrpc": "2.0", "id": 7}"#);
    assert_eq!(client.response(&json!(7))["error"]["code"], -32600);
    assert_eq!(client.error_code("note.nope", json!({})), -32601);
    assert_eq!(client.error_code("note.get", json!({})), -32602);
    assert_eq!(
        client.error_code("note.set_status", json!({"id": "x", "status": "done"})),
        -32602
    );
    assert_eq!(
        client.error_code("note.get", json!({"id": "01MISSING"})),
        -32001
    );
    let add = json!({"worktree": outside.path(), "anchor": cart_anchor(), "body": ""});
    assert_eq!(client.error_code("note.add", add), -32003);
    assert_eq!(client.ok("note.list", json!({})), json!([]));
}

#[test]
fn daemon_accepts_a_socket_passed_by_systemd() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    // fd 3 with LISTEN_FDS=1 and LISTEN_PID set to loomd's own pid, as systemd passes it. `exec`
    // keeps the shell's pid, and the listener arrives on stdin to be moved to fd 3.
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(r#"LISTEN_PID=$$ LISTEN_FDS=1 exec "$0" "$@" 3<&0 0</dev/null"#)
        .arg(env!("CARGO_BIN_EXE_loomd"))
        .arg("--socket")
        .arg(dir.path().join("unused.sock"))
        .arg("--vault")
        .arg(dir.path().join("vault"))
        .arg("--db")
        .arg(dir.path().join("index.db"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
        .spawn()
        .unwrap();

    let mut client = Client::connect(&socket);
    let listed = client.call("note.list", json!({}));

    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(listed, Ok(json!([])));
    assert!(!dir.path().join("unused.sock").exists());
}
