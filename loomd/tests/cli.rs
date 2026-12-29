//! Runs the real `loom` CLI against the real `loomd` on a temp socket, vault and database, from
//! inside a temp git repo.

use std::ffi::OsStr;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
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

    /// `loom` run in `cwd` with `input` on its stdin.
    fn loom_stdin(&self, cwd: &Path, args: &[&str], input: &str) -> Output {
        let mut child = loom(cwd, args)
            .env("LOOM_SOCKET", &self.socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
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

/// `loom` in `cwd` with a default socket where no loomd listens, so that it never asks the user's.
fn loom(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_loom"));
    command
        .current_dir(cwd)
        .args(args)
        .env_remove("LOOM_SOCKET")
        .env("XDG_RUNTIME_DIR", "/nonexistent");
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

fn stdout_json(out: &Output) -> Value {
    assert!(out.status.success(), "{}", stderr(out));
    serde_json::from_slice(&out.stdout).expect("prints JSON")
}

#[test]
fn cli_task_upsert_reads_params_on_stdin_and_prints_the_result_as_json() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let params = r#"{"source": "github", "external_id": "9001", "title": "Review shop#412",
                     "upstream": "open", "category": "review", "tags": ["review_requested"]}"#;

    let first = stdout_json(&daemon.loom_stdin(&repo.path, &["task", "upsert"], params));
    let again = stdout_json(&daemon.loom_stdin(&repo.path, &["task", "upsert"], params));

    assert_eq!(first["created"], true, "{first}");
    assert_eq!(first["task"]["title"], "Review shop#412");
    assert_eq!(first["task"]["triage"]["by"], "rule");
    assert_eq!(again["created"], false, "{again}");
    assert_eq!(again["changed"], json!([]));
    assert_eq!(again["task"]["id"], first["task"]["id"]);

    let out = daemon.loom_stdin(&repo.path, &["task", "upsert"], "not json");
    assert!(!out.status.success());
    let out = daemon.loom_stdin(&repo.path, &["task", "upsert"], r#"{"title": "x"}"#);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("source"), "{}", stderr(&out));
}

#[test]
fn cli_task_commands_add_list_set_claim_release_reply_and_finish_a_task() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;

    let added = daemon.json(
        cwd,
        &[
            "task",
            "add",
            "Fix the cart",
            "-m",
            "It drops discounts.",
            "--category",
            "bug",
            "--priority",
            "high",
            "--tag",
            "cart",
            "--tag",
            "money",
        ],
    );
    let id = added["id"].as_str().unwrap();
    assert_eq!(added["body"], "It drops discounts.\n");
    assert_eq!(added["category"], "bug");
    assert_eq!(added["triage"]["by"], "person");
    assert_eq!(added["priority"], "high");
    assert_eq!(added["tags"], json!(["cart", "money"]));
    let other = daemon.json(cwd, &["task", "add", "Write the docs"]);

    let listed = daemon.ok(cwd, &["task", "list"]);
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 2, "{listed}");
    for part in [id, "open", "bug", "Fix the cart"] {
        assert!(lines[0].contains(part), "{part} missing from {listed}");
    }
    let bugs = daemon.json(cwd, &["task", "list", "--category", "bug"]);
    assert_eq!(bugs.as_array().unwrap().len(), 1, "{bugs}");
    let untriaged = daemon.json(cwd, &["task", "list", "--needs-triage"]);
    assert_eq!(untriaged[0]["id"], other["id"], "{untriaged}");

    let set = daemon.json(cwd, &["task", "set", id, "--title", "Fix the cart total"]);
    assert_eq!(set["title"], "Fix the cart total");
    assert_eq!(set["category"], "bug");

    let claimed = daemon.json(cwd, &["task", "claim", id, "--by", "me@/src/shop"]);
    assert_eq!(claimed["claimed_by"], "me@/src/shop");
    assert_eq!(claimed["status"], "doing");
    let out = daemon.loom(cwd, &["task", "claim", id, "--by", "you@/src/shop"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("me@/src/shop"), "{}", stderr(&out));
    let doing = daemon.json(cwd, &["task", "list", "--status", "doing"]);
    assert_eq!(doing.as_array().unwrap().len(), 1, "{doing}");
    let unclaimed = daemon.json(cwd, &["task", "list", "--unclaimed"]);
    assert_eq!(unclaimed.as_array().unwrap().len(), 1, "{unclaimed}");
    assert_eq!(unclaimed[0]["id"], other["id"], "{unclaimed}");
    let released = daemon.json(cwd, &["task", "release", id]);
    assert_eq!(released["claimed_by"], Value::Null);
    assert_eq!(released["status"], "open");

    let replied = daemon.json(
        cwd,
        &["task", "reply", id, "-m", "Staged.", "--author", "anton"],
    );
    assert_eq!(replied["replies"][0]["author"], "anton");
    assert_eq!(replied["replies"][0]["body"], "Staged.");

    let done = daemon.ok(cwd, &["task", "done", id]);
    assert!(done.contains("done"), "{done}");
    let shown = daemon.ok(cwd, &["task", "show", id]);
    for part in [
        id,
        "done",
        "Fix the cart total",
        "It drops discounts.",
        "anton",
        "Staged.",
    ] {
        assert!(shown.contains(part), "{part} missing from {shown}");
    }
    assert_eq!(daemon.json(cwd, &["task", "show", id])["status"], "done");
    let open = daemon.json(cwd, &["task", "list"]);
    assert_eq!(open.as_array().unwrap().len(), 1, "{open}");
    let all = daemon.json(
        cwd,
        &["task", "list", "--status", "open", "--status", "done"],
    );
    assert_eq!(all.as_array().unwrap().len(), 2, "{all}");
}

#[test]
fn cli_task_list_ready_skips_a_blocked_task_and_claim_force_takes_it() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;
    let blocker = daemon.json(cwd, &["task", "add", "Blocker"]);
    let blocker = blocker["id"].as_str().unwrap();
    let blocked = daemon.json(cwd, &["task", "add", "Blocked", "--blocked-by", blocker]);
    let blocked = blocked["id"].as_str().unwrap();

    let ready = daemon.json(cwd, &["task", "list", "--ready"]);
    let refused = daemon.loom(cwd, &["task", "claim", blocked]);
    let forced = daemon.json(cwd, &["task", "claim", blocked, "--force"]);

    assert_eq!(ready.as_array().unwrap().len(), 1, "{ready}");
    assert_eq!(ready[0]["id"], blocker);
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("Blocker"), "{}", stderr(&refused));
    assert_eq!(forced["status"], "doing");
}

#[test]
fn cli_task_request_research_and_drop_a_task() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;
    let added = daemon.json(cwd, &["task", "add", "Fix the cart"]);
    let id = added["id"].as_str().unwrap();
    daemon.json(cwd, &["task", "add", "Write the docs"]);

    let asked = daemon.json(
        cwd,
        &["task", "request", id, "Why does it fail?", "--by", "anton"],
    );
    assert_eq!(asked["request"]["by"], "anton");
    assert_eq!(asked["request"]["body"], "Why does it fail?");
    let pending = daemon.json(cwd, &["task", "list", "--requested"]);
    assert_eq!(pending.as_array().unwrap().len(), 1, "{pending}");
    assert_eq!(pending[0]["id"], id);
    let bare = daemon.json(cwd, &["task", "request", id]);
    assert_eq!(bare["request"]["body"], "");

    let out = daemon.loom_stdin(
        cwd,
        &[
            "task",
            "research",
            id,
            "--author",
            "scout",
            "--heading",
            "Findings",
            "--json",
        ],
        "It is the cart.\n",
    );
    let text = stdout_json(&out)["research"]["text"].clone();
    let text = text.as_str().unwrap();
    assert!(text.starts_with("## Findings\n\n_scout, "), "{text}");
    assert!(text.ends_with("_\n\nIt is the cart.\n"), "{text}");

    let dropped = daemon.ok(cwd, &["task", "drop", id]);
    assert!(dropped.contains("dropped"), "{dropped}");
    let open = daemon.json(cwd, &["task", "list"]);
    assert_eq!(open.as_array().unwrap().len(), 1, "{open}");
    assert_eq!(daemon.json(cwd, &["task", "show", id])["status"], "dropped");
}

#[test]
fn cli_document_commands_write_and_show_a_document_of_a_task_and_a_plan() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;
    let task = daemon.json(cwd, &["task", "add", "Fix the cart"]);
    let id = task["id"].as_str().unwrap();
    daemon.ok(cwd, &["plan", "add", "cart-fix", "Fix the cart"]);

    for owner in [id, "cart-fix"] {
        let args = [
            "document",
            "append",
            owner,
            "design",
            "--author",
            "scout",
            "--heading",
            "Shape",
        ];
        let out = daemon.loom_stdin(cwd, &args, "- Keep the cart.\n");
        assert!(out.status.success(), "{}", stderr(&out));
        let edit = [
            "document", "edit", owner, "design", "--old", "- Keep", "--new", "- Drop",
        ];
        let edited = daemon.ok(cwd, &edit);
        let shown = daemon.ok(cwd, &["document", "show", owner, "design"]);

        assert_eq!(edited, format!("{owner}  design\n"));
        assert!(shown.starts_with("## Shape\n\n_scout, "), "{shown}");
        assert!(shown.ends_with("_\n\n- Drop the cart.\n"), "{shown}");
    }
    let task = daemon.ok(cwd, &["task", "show", id]);
    let plan = daemon.ok(cwd, &["plan", "show", "cart-fix"]);
    for shown in [task, plan] {
        assert!(shown.contains("documents: design\n"), "{shown}");
    }
}

#[test]
fn cli_document_comment_quotes_the_lines_and_comment_done_clears_it() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;
    daemon.ok(cwd, &["plan", "add", "cart-fix", "Fix the cart"]);
    let append = [
        "document", "append", "cart-fix", "design", "--author", "scout",
    ];
    daemon.loom_stdin(cwd, &append, "Keep the cart.\n\nDrop the tax.\n");
    let comment = [
        "document", "comment", "cart-fix", "design", "5-7", "-m", "Why?", "--by", "anton",
    ];

    let commented = daemon.json(cwd, &comment);
    let shown = daemon.ok(cwd, &["document", "show", "cart-fix", "design"]);
    let plan = daemon.ok(cwd, &["plan", "show", "cart-fix"]);
    let beyond = daemon.loom(
        cwd,
        &[
            "document", "comment", "cart-fix", "design", "99", "-m", "Why?",
        ],
    );
    let id = commented["comments"][0]["id"].as_str().unwrap();
    let cleared = daemon.json(cwd, &["document", "comment-done", "cart-fix", "design", id]);

    assert_eq!(commented["comments"][0]["by"], "anton");
    assert_eq!(
        commented["comments"][0]["snippet"],
        "Keep the cart.\n\nDrop the tax.\n"
    );
    for part in [id, "anton", "lines 5-7", "> Keep the cart.", "Why?"] {
        assert!(shown.contains(part), "{part} missing from {shown}");
    }
    assert!(plan.contains("documents: design (1 comment)\n"), "{plan}");
    assert!(!beyond.status.success());
    assert!(
        stderr(&beyond).contains("has no lines 99-99"),
        "{}",
        stderr(&beyond)
    );
    assert_eq!(cleared["comments"], json!([]));
}

#[test]
fn cli_plan_commands_run_a_plan_from_proposal_to_archived_doc() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;

    let added = daemon.json(
        cwd,
        &[
            "plan",
            "add",
            "cart-fix",
            "Fix the cart",
            "-m",
            "Why.",
            "--repo",
            "acme/shop",
            "--step",
            "Contract",
            "--step",
            "Code",
        ],
    );
    assert_eq!(added["status"], "proposed");
    assert_eq!(added["repos"], json!(["acme/shop"]));
    let tree = added["tree"].as_array().unwrap();
    assert_eq!(tree.len(), 2, "{added}");
    let code = tree[1]["id"].as_str().unwrap();

    let expanded = daemon.json(
        cwd,
        &[
            "plan", "expand", "cart-fix", "--parent", code, "--step", "Tests",
        ],
    );
    let tests = expanded["tree"][1]["children"][0]["id"].as_str().unwrap();
    let set = daemon.json(
        cwd,
        &["plan", "set", "cart-fix", "--title", "Fix the cart total"],
    );
    assert_eq!(set["title"], "Fix the cart total");

    let listed = daemon.ok(cwd, &["plan", "list"]);
    for part in ["cart-fix", "proposed", "Fix the cart total"] {
        assert!(listed.contains(part), "{part} missing from {listed}");
    }
    let shown = daemon.ok(cwd, &["plan", "show", "cart-fix"]);
    for part in ["Why.", "Contract", "Code", "Tests", tests] {
        assert!(shown.contains(part), "{part} missing from {shown}");
    }

    assert_eq!(
        daemon.json(cwd, &["plan", "start", "cart-fix"])["status"],
        "in_progress"
    );
    for step in [tree[0]["id"].as_str().unwrap(), code, tests] {
        daemon.ok(cwd, &["task", "done", step]);
    }
    let completed = daemon.json(cwd, &["plan", "complete", "cart-fix"]);
    assert_eq!(completed["status"], "completed");

    let out = daemon.loom_stdin(
        cwd,
        &["plan", "archive", "cart-fix"],
        "# Cart fix\n\nDone.\n",
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let doc = daemon.vault().join("docs/cart-fix.md");
    assert_eq!(
        std::fs::read_to_string(doc).unwrap(),
        "# Cart fix\n\nDone.\n"
    );
    assert_eq!(daemon.json(cwd, &["plan", "list"]), json!([]));
    let archived = daemon.json(cwd, &["plan", "list", "--status", "archived"]);
    assert_eq!(archived[0]["slug"], "cart-fix", "{archived}");
}

#[test]
fn cli_plan_goal_prints_a_goal_command_and_fails_without_a_goal() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;
    daemon.ok(
        cwd,
        &[
            "plan",
            "add",
            "cart-fix",
            "Fix the cart",
            "--goal",
            "Tax is\n  right",
        ],
    );
    daemon.ok(cwd, &["plan", "add", "loose", "No goal"]);

    let goal = daemon.ok(cwd, &["plan", "goal", "cart-fix"]);
    let missing = daemon.loom(cwd, &["plan", "goal", "loose"]);

    assert_eq!(
        goal,
        "/goal Work the loom plan cart-fix for this repo with the loom:plan and loom:tasks \
         skills until this holds: Tax is right\n"
    );
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("plan loose has no goal"),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn cli_plan_reply_appends_a_reply_by_the_author_given() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let cwd = &repo.path;
    daemon.ok(cwd, &["plan", "add", "cart-fix", "Fix the cart"]);

    let replied = daemon.json(
        cwd,
        &[
            "plan",
            "reply",
            "cart-fix",
            "-m",
            "Decided: keep the discount.",
            "--author",
            "anton",
        ],
    );

    assert_eq!(replied["replies"][0]["author"], "anton");
    assert_eq!(replied["replies"][0]["body"], "Decided: keep the discount.");
}

#[test]
fn cli_github_source_upserts_one_task_per_thread_into_a_real_loomd() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sources/github");
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(source.join("testdata/bin/gh"), bin.join("gh")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_loom"), bin.join("loom")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let expected = std::fs::read_to_string(source.join("testdata/upserts.jsonl")).unwrap();

    for _ in 0..2 {
        let out = Command::new(source.join("loom-github"))
            .current_dir(&repo.path)
            .env("PATH", &path)
            .env("HOME", tmp.path())
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .env("LOOM_SOCKET", &daemon.socket)
            .env("LOOM_GITHUB_ORGS", "other-org ACME")
            .env("GH_STUB_LOG", tmp.path().join("gh.log"))
            .env("GH_STUB_API", source.join("testdata/api"))
            .env(
                "GH_STUB_NOTIFICATIONS",
                source.join("testdata/notifications.json"),
            )
            .env_remove("LOOM_GITHUB_STATE")
            .output()
            .unwrap();
        assert!(out.status.success(), "loom-github: {}", stderr(&out));
    }

    let tasks = daemon.json(
        &repo.path,
        &[
            "task", "list", "--source", "github", "--status", "open", "--status", "done",
        ],
    );
    let ids: Vec<&str> = tasks
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["external_id"].as_str().unwrap())
        .collect();
    let mut wanted: Vec<String> = expected
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["external_id"].to_string())
        .map(|id| id.trim_matches('"').to_owned())
        .collect();
    let mut got: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    wanted.sort();
    got.sort();
    assert_eq!(got, wanted);
}

#[test]
fn cli_repo_json_prints_repo_worktree_main_and_branch_without_loomd() {
    let repo = Repo::new();
    let socket = repo.path.join("no-such.sock");

    let out = loom(&repo.lib(), &["repo", "--json"])
        .env("LOOM_SOCKET", &socket)
        .output()
        .unwrap();

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout_json(&out),
        json!({
            "repo": "acme/shop",
            "worktree": repo.path.to_str().unwrap(),
            "main": true,
            "branch": "feat",
        })
    );
}

#[test]
fn cli_repo_gives_the_name_repos_toml_has_in_every_worktree() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let linked = repo.path.parent().unwrap().join("shop-fix");
    let args = ["worktree", "add", "-q", linked.to_str().unwrap()];
    git(&repo.path, &args);
    let text = format!("[[repo]]\nname = \"shop\"\npath = {:?}\n", repo.path);
    std::fs::write(daemon.vault().join("repos.toml"), text).unwrap();

    let main = daemon.json(&repo.path, &["repo"]);
    let linked = daemon.ok(&linked, &["repo"]);

    assert_eq!(main["repo"], "shop");
    assert!(linked.starts_with("repo: shop\n"), "{linked}");
}

#[test]
fn cli_repo_gives_the_remotes_name_where_the_path_is_not_utf8() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let odd = repo.path.with_file_name(OsStr::from_bytes(b"shop-\xff"));
    std::fs::rename(&repo.path, &odd).unwrap();

    let out = daemon.loom(&odd, &["repo"]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert!(out.stdout.starts_with(b"repo: acme/shop\n"));
}

#[test]
fn cli_repo_gives_the_remotes_name_soon_and_quietly_when_loomd_hangs() {
    let repo = Repo::new();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("loomd.sock");
    let _hanging = UnixListener::bind(&socket).unwrap();
    let start = Instant::now();

    let out = loom(&repo.path, &["repo", "--json"])
        .env("LOOM_SOCKET", &socket)
        .output()
        .unwrap();
    let took = start.elapsed();

    assert!(took < Duration::from_secs(1), "{took:?}");
    assert!(out.status.success());
    assert_eq!(stdout_json(&out)["repo"], "acme/shop");
    assert_eq!(stderr(&out), "");
}

#[test]
fn cli_repo_takes_a_path_relative_to_the_cwd() {
    let repo = Repo::new();
    let above = repo.path.parent().unwrap();
    std::fs::create_dir(repo.path.join("list")).unwrap();

    for (cwd, path) in [
        (above, "shop/lib"),
        (above, repo.path.to_str().unwrap()),
        (&repo.lib(), ".."),
        (&repo.path, "."),
        (&repo.path, "./list"),
    ] {
        let out = loom(cwd, &["repo", path, "--json"]).output().unwrap();

        assert!(out.status.success(), "{path}: {}", stderr(&out));
        assert_eq!(
            stdout_json(&out)["worktree"],
            json!(repo.path),
            "{path} in {}",
            cwd.display()
        );
    }
}

#[test]
fn cli_worktree_prints_the_tasks_and_plan_steps_that_point_at_a_directory() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let lib = repo.lib();
    let task = daemon.json(&lib, &["task", "add", "Cart", "--worktree", "."]);
    daemon.ok(&lib, &["plan", "add", "cart-fix", "Fix the cart"]);
    let step = daemon.json(
        &lib,
        &[
            "task",
            "add",
            "Code",
            "--worktree",
            ".",
            "--plan",
            "cart-fix",
        ],
    );

    let own = daemon.ok(&lib, &["worktree"]);
    let named = daemon.ok(repo.path.parent().unwrap(), &["worktree", "shop/lib"]);
    let json = daemon.json(&lib, &["worktree", ".."]);

    let lines: Vec<&str> = own.lines().collect();
    assert_eq!(lines.len(), 3, "{own}");
    assert!(lines[0].starts_with(task["id"].as_str().unwrap()), "{own}");
    assert!(lines[1].starts_with(step["id"].as_str().unwrap()), "{own}");
    assert_eq!(lines[2], "  step of cart-fix (proposed): Fix the cart");
    assert_eq!(named, own);
    assert_eq!(json["worktree"], json!(repo.path));
    assert_eq!(json["tasks"][1]["step_of"]["slug"], "cart-fix");
}

#[test]
fn cli_worktree_says_when_nothing_points_at_it_and_fails_outside_git() {
    let daemon = Daemon::start();
    let repo = Repo::new();

    let none = daemon.ok(&repo.lib(), &["worktree"]);
    let none_archived = daemon.ok(&repo.lib(), &["worktree", "--archived"]);
    let outside = daemon.loom(repo.path.parent().unwrap(), &["worktree"]);

    assert_eq!(
        none,
        format!(
            "no live task or plan step points at {}\n",
            repo.path.display()
        )
    );
    assert_eq!(none_archived, none.replace("live ", ""));
    assert!(!outside.status.success());
    assert_eq!(stderr(&outside).lines().count(), 1, "{}", stderr(&outside));
}

/// A connection to loomd holding `labels` as `by` for as long as the stream is kept.
fn holder(daemon: &Daemon, by: &str, labels: &[&str], exclusive: bool) -> UnixStream {
    let mut stream = UnixStream::connect(&daemon.socket).unwrap();
    let params = json!({"labels": labels, "exclusive": exclusive, "by": by});
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "labels.take", "params": params});
    stream.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).unwrap();
    assert!(answer.contains("since"), "{answer}");
    stream
}

#[test]
fn cli_labels_prints_who_holds_the_labels_given() {
    let daemon = Daemon::start();
    let cwd = daemon.vault();
    let _one = holder(&daemon, "one", &["fruit=pear", "colour=green"], false);
    let _two = holder(&daemon, "two", &["colour=red"], true);

    let all = daemon.ok(&cwd, &["labels"]);
    let pear = daemon.ok(&cwd, &["labels", "fruit=pear", "colour=green"]);
    let json = daemon.json(&cwd, &["labels", "colour=red"]);

    let lines: Vec<&str> = all.lines().collect();
    assert_eq!(lines.len(), 2, "{all}");
    assert!(
        lines[0].ends_with("  shared     one  colour=green fruit=pear"),
        "{all}"
    );
    assert!(lines[1].ends_with("  exclusive  two  colour=red"), "{all}");
    assert_eq!(pear.lines().collect::<Vec<_>>(), lines[..1]);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["by"], "two");
}

#[test]
fn cli_labels_says_when_nobody_holds_them() {
    let daemon = Daemon::start();
    let cwd = daemon.vault();

    let none = daemon.ok(&cwd, &["labels"]);
    let none_named = daemon.ok(&cwd, &["labels", "colour=green", "fruit=pear"]);
    let json = daemon.json(&cwd, &["labels"]);

    assert_eq!(none, "no session holds labels\n");
    assert_eq!(none_named, "no session holds colour=green fruit=pear\n");
    assert_eq!(json, json!([]));
}

#[test]
fn cli_repo_options_take_a_path_when_it_starts_as_one() {
    let daemon = Daemon::start();
    let repo = Repo::new();
    let lib = repo.lib();
    // A directory that would match, were a bare `a/b` read as a path.
    std::fs::create_dir_all(repo.path.join("acme/blog")).unwrap();

    let added = daemon.json(&lib, &["task", "add", "Cart", "--repo", "."]);
    let id = added["id"].as_str().unwrap();
    let named = daemon.json(&repo.path, &["task", "set", id, "--repo", "acme/blog"]);
    let set = daemon.json(&lib, &["task", "set", id, "--repo", "../lib"]);
    let tasks = daemon.json(&lib, &["task", "list", "--repo", ".."]);
    let plan = daemon.json(&repo.path, &["plan", "add", "p", "P", "--repo", "./lib"]);
    let plan_set = daemon.json(
        &lib,
        &["plan", "set", "p", "--repo", "acme/api", "--repo", ".."],
    );
    let plans = daemon.json(
        &lib,
        &["plan", "list", "--repo", repo.path.to_str().unwrap()],
    );

    assert_eq!(added["repo"], "acme/shop");
    assert_eq!(named["repo"], "acme/blog");
    assert_eq!(set["repo"], "acme/shop");
    assert_eq!(tasks[0]["id"], added["id"]);
    assert_eq!(plan["repos"], json!(["acme/shop"]));
    assert_eq!(plan_set["repos"], json!(["acme/api", "acme/shop"]));
    assert_eq!(plans[0]["slug"], "p");
}

#[test]
fn cli_repo_list_prints_each_configured_repo_and_json_prints_the_result() {
    let repo = Repo::new();
    let path = repo.path.to_str().unwrap().to_owned();
    let daemon = Daemon::start_with(|vault| {
        let text = format!(
            "[[repo]]\nname = \"acme/shop\"\npath = \"{path}\"\ndescription = \"The shop.\"\n\
             [[repo]]\nname = \"acme/gone\"\npath = \"/nonexistent/gone\"\n"
        );
        std::fs::write(vault.join("repos.toml"), text).unwrap();
    });

    let listed = daemon.ok(&repo.path, &["repo", "list"]);
    let json = daemon.json(&repo.path, &["repo", "list"]);

    assert_eq!(
        listed,
        format!("acme/shop  {path}  The shop.\nacme/gone  /nonexistent/gone  (missing)\n")
    );
    assert_eq!(json[0]["worktrees"], json!([path]));
    assert_eq!(json[1]["missing"], true);
}

#[test]
fn cli_repo_in_a_linked_worktree_without_a_remote_is_not_main() {
    let repo = Repo::new();
    git(&repo.path, &["remote", "remove", "origin"]);
    let linked = repo.path.parent().unwrap().join("shop-fix");
    git(
        &repo.path,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );

    let out = loom(&linked, &["repo", "--json"]).output().unwrap();

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout_json(&out),
        json!({
            "repo": null,
            "worktree": linked.to_str().unwrap(),
            "main": false,
            "branch": null,
        })
    );
}

#[test]
fn cli_repo_prints_one_key_and_value_per_line() {
    let repo = Repo::new();

    let out = loom(&repo.path, &["repo"]).output().unwrap();

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "repo: acme/shop\nworktree: {}\nmain: true\nbranch: feat\n",
            repo.path.display()
        )
    );
}

#[test]
fn cli_repo_outside_git_fails_with_one_line() {
    let dir = tempfile::tempdir().unwrap();

    let out = loom(dir.path(), &["repo"]).output().unwrap();

    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert_eq!(stderr(&out).lines().count(), 1, "{}", stderr(&out));
}

#[test]
fn cli_message_send_records_a_stated_sender_and_says_who_it_reached() {
    let daemon = Daemon::start();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let _pear = holder(&daemon, "pear", &["fruit=pear", "colour=red"], false);
    let send = [
        "message",
        "send",
        "fruit=pear",
        "--from",
        "ann",
        "-m",
        "Ripe?",
    ];

    let mut labelled = loom(&cwd, &send);
    labelled
        .env("LOOM_SOCKET", &daemon.socket)
        .env("LOOM_LABELS", "colour=green");
    let out = labelled.output().unwrap();
    let listed = daemon.json(&cwd, &["message", "list"]);
    let id = listed[0]["id"].as_str().unwrap();
    let shown = daemon.ok(&cwd, &["message", "show", id]);

    let said = String::from_utf8(out.stdout).unwrap();
    assert_eq!(said, format!("{id}  sent to colour=red fruit=pear\n"));
    let from = json!({"by": "ann", "labels": [], "stated": true});
    assert_eq!(listed[0]["from"], from);
    let created = listed[0]["created"].as_str().unwrap();
    assert_eq!(
        shown,
        format!(
            "{id}  {created}  unread  ann (stated)  fruit=pear\n\
             reached: colour=red fruit=pear, not pushed, not read\n\
             \nRipe?\n"
        )
    );
}

#[test]
fn cli_message_send_reads_the_body_from_stdin_and_takes_references() {
    let daemon = Daemon::start();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let task = daemon.json(&cwd, &["task", "add", "Tax"]);
    let task_ref = format!("task:{}", task["id"].as_str().unwrap());
    let args = [
        "message",
        "send",
        "fruit=pear",
        "--from",
        "ann",
        "--expects-answer",
        "--ref",
        &task_ref,
        "--ref",
        "path:lib/cart.rb",
        "--json",
    ];

    let out = daemon.loom_stdin(&cwd, &args, "Which tax\napplies?\n");
    let sent = stdout_json(&out);
    let held = daemon.ok(&cwd, &["message", "list", "--held"]);
    let whole = daemon.json(&cwd, &["message", "show", sent["id"].as_str().unwrap()]);

    assert_eq!(sent["outcome"], "held");
    assert_eq!(sent["expects_answer"], true);
    let refs = json!([
        {"type": "task", "id": task["id"]},
        {"type": "path", "path": cwd.join("lib/cart.rb")},
    ]);
    assert_eq!(sent["refs"], refs);
    assert_eq!(whole["body"], "Which tax\napplies?\n");
    assert!(
        held.contains("  held    ann (stated)  fruit=pear\n"),
        "{held}"
    );
}

#[test]
fn cli_message_send_needs_a_sender_an_address_and_a_known_kind_of_reference() {
    let daemon = Daemon::start();
    let dir = tempfile::tempdir().unwrap();
    let refused = [
        vec!["message", "send", "fruit=pear", "-m", "Hi"],
        vec!["message", "send", "--from", "ann", "-m", "Hi"],
        vec![
            "message", "send", "a=b", "--from", "ann", "-m", "Hi", "--ref", "x",
        ],
        vec![
            "message", "send", "a=b", "--from", "ann", "-m", "Hi", "--ref", "chore:x",
        ],
    ];

    for args in refused {
        let out = daemon.loom(dir.path(), &args);
        assert!(!out.status.success(), "{args:?}");
    }

    let listed = daemon.ok(dir.path(), &["message", "list"]);
    assert_eq!(listed, "");
}
