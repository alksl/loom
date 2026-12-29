//! The harness the daemon tests share: a real loomd on a temp socket, vault and database, and a
//! client speaking NDJSON JSON-RPC 2.0 to it the way nvim and `loom mcp` do.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const WAIT: Duration = Duration::from_secs(5);
/// Long enough for a duplicate event to arrive if loomd were going to send one.
pub const QUIET: Duration = Duration::from_millis(400);

pub struct Daemon {
    child: Child,
    dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Daemon {
    pub fn start() -> Daemon {
        Daemon::start_with(|_| {})
    }

    /// Starts loomd after `setup` has had a chance to put files in the vault.
    pub fn start_with(setup: impl FnOnce(&Path)) -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        setup(&vault);
        let socket = dir.path().join("run/loomd.sock");
        let child = spawn(dir.path(), &socket);
        let mut daemon = Daemon { child, dir, socket };
        daemon.wait_for_socket();
        daemon
    }

    /// Stops loomd, so its clients see the connection close.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Starts loomd again on the same socket, vault and database.
    pub fn start_again(&mut self) {
        self.child = spawn(self.dir.path(), &self.socket);
        self.wait_for_socket();
    }

    pub fn wait_for_socket(&mut self) {
        let deadline = Instant::now() + WAIT;
        while UnixStream::connect(&self.socket).is_err() {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("loomd exited with {status}: {}", self.stderr());
            }
            assert!(Instant::now() < deadline, "loomd never bound its socket");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn vault(&self) -> PathBuf {
        self.dir.path().join("vault")
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn client(&self) -> Client {
        Client::connect(&self.socket)
    }

    /// Stops loomd and starts it again on the same vault.
    pub fn restart(&mut self) {
        self.kill();
        self.start_again();
    }

    /// Stops loomd and returns everything it logged.
    pub fn stderr(&mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut out = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            std::io::Read::read_to_string(&mut stderr, &mut out).unwrap();
        }
        out
    }
}

fn spawn(dir: &Path, socket: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_loomd"))
        .arg("--socket")
        .arg(socket)
        .arg("--vault")
        .arg(dir.join("vault"))
        .arg("--db")
        .arg(dir.join("index.db"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Client {
    writer: UnixStream,
    lines: mpsc::Receiver<Value>,
    events: VecDeque<Value>,
    next_id: u64,
}

impl Client {
    pub fn connect(socket: &Path) -> Client {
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

    /// Closes the connection, as a process that ends does.
    pub fn close(self) {
        self.writer.shutdown(std::net::Shutdown::Both).unwrap();
    }

    pub fn send_line(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).unwrap();
        self.writer.write_all(b"\n").unwrap();
    }

    /// The response to the request with `id`, keeping any events that arrive first.
    pub fn response(&mut self, id: &Value) -> Value {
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

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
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

    pub fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method} failed: {e}"))
    }

    pub fn error_code(&mut self, method: &str, params: Value) -> i64 {
        match self.call(method, params) {
            Ok(result) => panic!("{method} succeeded: {result}"),
            Err(error) => error["code"].as_i64().unwrap(),
        }
    }

    pub fn event(&mut self) -> Value {
        if let Some(event) = self.events.pop_front() {
            return event;
        }
        let event = self.lines.recv_timeout(WAIT).expect("no event from loomd");
        assert_eq!(event["jsonrpc"], "2.0", "{event}");
        assert!(event.get("id").is_none(), "not an event: {event}");
        event
    }

    /// Forgets the events of `method` that came before the last response.
    pub fn skip(&mut self, method: &str) {
        self.events.retain(|event| event["method"] != method);
    }

    pub fn no_event(&mut self) {
        if let Some(event) = self.events.pop_front() {
            panic!("unexpected event: {event}");
        }
        if let Ok(event) = self.lines.recv_timeout(QUIET) {
            panic!("unexpected event: {event}");
        }
    }
}

/// Runs git in `dir`, isolated from the user's git config, and returns trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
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

pub const CART: &str = "class Cart\n  def total\n    items.sum(&:price)\n  end\nend\n";

/// Lists `repo` as `shop` in the vault's `repos.toml`.
pub fn list_as_shop(daemon: &Daemon, repo: &Repo) {
    let text = format!("[[repo]]\nname = \"shop\"\npath = {:?}\n", repo.path);
    std::fs::write(daemon.vault().join("repos.toml"), text).unwrap();
}

/// A repo on branch `feat` whose origin is `git@example.com:acme/<name>.git`, with one commit.
pub struct Repo {
    _dir: tempfile::TempDir,
    pub path: PathBuf,
}

impl Repo {
    pub fn new(name: &str) -> Repo {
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

    pub fn worktree(&self) -> String {
        self.path.to_str().unwrap().to_owned()
    }

    pub fn head(&self) -> String {
        git(&self.path, &["rev-parse", "HEAD"])
    }
}
