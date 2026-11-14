//! Runs the real `loom` CLI against the real `loomd` on a temp socket, vault and database, from
//! inside a temp git repo.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const CART: &str = "class Cart\n  def total\n    items.sum(&:price)\n  end\nend\n";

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
        let mut child = Command::new(env!("CARGO_BIN_EXE_loomd"))
            .arg("--socket")
            .arg(&socket)
            .arg("--vault")
            .arg(&vault)
            .arg("--db")
            .arg(dir.path().join("index.db"))
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&socket).is_err() {
            assert!(child.try_wait().unwrap().is_none(), "loomd exited");
            assert!(Instant::now() < deadline, "loomd never bound its socket");
            std::thread::sleep(Duration::from_millis(10));
        }
        Daemon { child, dir, socket }
    }

    fn vault(&self) -> PathBuf {
        self.dir.path().join("vault")
    }

    /// `loom` run in `cwd` against this loomd, which it finds through `LOOM_SOCKET`.
    fn loom(&self, cwd: &Path, args: &[&str]) -> Output {
        loom(cwd, args)
            .env("LOOM_SOCKET", &self.socket)
            .output()
            .unwrap()
    }

    /// Like [`Daemon::loom`], but must succeed; returns stdout.
    fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.loom(cwd, args);
        assert!(
            out.status.success(),
            "loom {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, cwd: &Path, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        serde_json::from_str(&self.ok(cwd, &args)).expect("--json prints JSON")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `loom` in `cwd` with no socket from the caller's environment.
fn loom(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_loom"));
    command
        .current_dir(cwd)
        .args(args)
        .env_remove("LOOM_SOCKET");
    command
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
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
    assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repo `shop` on branch `feat` with `lib/cart.rb` committed as "Add the cart".
struct Repo {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop");
        std::fs::create_dir_all(path.join("lib")).unwrap();
        let path = path.canonicalize().unwrap();
        git(&path, &["init", "-q", "-b", "feat"]);
        git(
            &path,
            &["remote", "add", "origin", "git@example.com:acme/shop.git"],
        );
        std::fs::write(path.join("lib/cart.rb"), CART).unwrap();
        git(&path, &["add", "-A"]);
        git(&path, &["commit", "-q", "-m", "Add the cart"]);
        Repo { _dir: dir, path }
    }

    fn lib(&self) -> PathBuf {
        self.path.join("lib")
    }
}

#[test]
fn cli_note_add_reads_the_snippet_and_list_and_show_find_it() {
    let daemon = Daemon::start();
    let repo = Repo::new();

    let added = daemon.json(&repo.lib(), &["note", "add", "cart.rb:2-3", "-m", "Lost."]);

    let id = added["id"].as_str().unwrap();
    assert_eq!(
        added["anchor"],
        json!({"type": "range", "path": "lib/cart.rb", "start": 2, "end": 3, "state": "ok",
               "snippet": "  def total\n    items.sum(&:price)\n"})
    );
    assert_eq!(added["body"], "Lost.\n");
    assert_eq!(added["repo"]["worktree"], repo.path.to_str().unwrap());
    assert_eq!(daemon.json(&repo.path, &["note", "show", id]), added);

    let listed = daemon.ok(&repo.lib(), &["note", "list"]);
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 1, "{listed}");
    for part in [id, "open", "ok", "lib/cart.rb:2-3"] {
        assert!(lines[0].contains(part), "{part} missing from {listed}");
    }
    assert_eq!(
        daemon.json(&repo.path, &["note", "list", "--status", "addressed"]),
        json!([])
    );
    assert_eq!(
        daemon.json(&repo.path, &["note", "list", "--all"])[0]["id"],
        id
    );

    let shown = daemon.ok(&repo.path, &["note", "show", id]);
    for part in [id, "lib/cart.rb:2-3", "items.sum(&:price)", "Lost."] {
        assert!(shown.contains(part), "{part} missing from {shown}");
    }
}

#[test]
fn cli_note_add_with_rev_pins_the_anchor_and_reads_the_snippet_at_that_commit() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let head = git(&repo.path, &["rev-parse", "HEAD"]);
    std::fs::write(repo.lib().join("cart.rb"), "# rewritten\n").unwrap();

    let added = daemon.json(
        &repo.path,
        &[
            "note",
            "add",
            "lib/cart.rb:3",
            "--rev",
            "HEAD",
            "-m",
            "Lost.\n",
        ],
    );

    assert_eq!(
        added["anchor"],
        json!({"type": "range", "path": "lib/cart.rb", "start": 3, "end": 3, "rev": head,
               "subject": "Add the cart", "state": "ok", "snippet": "    items.sum(&:price)\n"})
    );
    assert_eq!(added["body"], "Lost.\n");
}

#[test]
fn cli_note_add_rejects_a_range_outside_the_file() {
    let daemon = Daemon::start();
    let repo = Repo::new();

    let out = daemon.loom(&repo.path, &["note", "add", "lib/cart.rb:4-9", "-m", "x"]);

    assert!(!out.status.success());
    assert!(stderr(&out).contains("lib/cart.rb"), "{}", stderr(&out));
    assert_eq!(
        daemon.json(&repo.path, &["note", "list", "--all"]),
        json!([])
    );
}

#[test]
fn cli_note_refresh_reports_moved_anchors_and_rm_deletes_the_note() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let added = daemon.json(
        &repo.path,
        &["note", "add", "lib/cart.rb:3-3", "-m", "Lost."],
    );
    let id = added["id"].as_str().unwrap();
    let file = PathBuf::from(added["file"].as_str().unwrap());
    std::fs::write(repo.lib().join("cart.rb"), format!("# frozen\n{CART}")).unwrap();

    let refreshed = daemon.ok(&repo.lib(), &["note", "refresh"]);

    assert!(refreshed.contains(id), "{refreshed}");
    assert!(refreshed.contains("lib/cart.rb:4-4"), "{refreshed}");
    let again = daemon.json(&repo.lib(), &["note", "refresh"]);
    assert_eq!(again, json!({"changed": [], "failed": []}));

    assert_eq!(daemon.ok(&repo.path, &["note", "rm", id]), "");
    assert!(!file.exists());
    assert_eq!(daemon.json(&repo.path, &["note", "list"]), json!([]));
}

#[test]
fn cli_reindex_counts_the_notes_it_indexed_and_skipped() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    daemon.ok(
        &repo.path,
        &["note", "add", "lib/cart.rb:3-3", "-m", "Lost."],
    );
    let dir = daemon.vault().join("notes/acme-shop");
    std::fs::write(dir.join("broken.md"), "no frontmatter\n").unwrap();

    assert_eq!(
        daemon.json(&repo.path, &["reindex"]),
        json!({"indexed": 1, "skipped": 1})
    );
    assert_eq!(
        daemon.ok(&repo.path, &["reindex"]),
        "indexed 1, skipped 1\n"
    );
}

#[test]
fn cli_prints_the_daemon_error_message() {
    let daemon = Daemon::start();
    let repo = Repo::new();

    let out = daemon.loom(&repo.path, &["note", "show", "01MISSING"]);

    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("no note has id 01MISSING"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn cli_names_the_socket_it_cannot_reach() {
    let repo = Repo::new();
    let run = tempfile::tempdir().unwrap();
    let flag = run.path().join("flag.sock");
    let env = run.path().join("env.sock");
    let default = run.path().join("loom/loomd.sock");

    let out = loom(
        &repo.path,
        &["--socket", flag.to_str().unwrap(), "note", "list"],
    )
    .env("LOOM_SOCKET", &env)
    .output()
    .unwrap();
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(flag.to_str().unwrap()),
        "{}",
        stderr(&out)
    );

    let out = loom(&repo.path, &["note", "list"])
        .env("LOOM_SOCKET", &env)
        .output()
        .unwrap();
    assert!(
        stderr(&out).contains(env.to_str().unwrap()),
        "{}",
        stderr(&out)
    );

    let out = loom(&repo.path, &["note", "list"])
        .env("XDG_RUNTIME_DIR", run.path())
        .output()
        .unwrap();
    assert!(
        stderr(&out).contains(default.to_str().unwrap()),
        "{}",
        stderr(&out)
    );
}
