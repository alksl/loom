//! `task.*` against a real loomd on a temp socket and vault: the methods, their errors, the
//! events they send, and the watcher and index for task files.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Client, Daemon, Repo};
use serde_json::{Value, json};

fn file(task: &Value) -> PathBuf {
    PathBuf::from(task["file"].as_str().unwrap())
}

fn add(client: &mut Client, params: Value) -> Value {
    client.ok("task.add", params)
}

fn upsert(client: &mut Client, params: Value) -> Value {
    client.ok("task.upsert", params)
}

fn github(external_id: &str, extra: Value) -> Value {
    let mut params = json!({"source": "github", "external_id": external_id,
                            "title": format!("Notification {external_id}")});
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    params
}

fn ids(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect()
}

const CATEGORIES: &str = "[[category]]\nname = \"review\"\ndescription = \"A review.\"\n\
                          [[category]]\nname = \"ci\"\ndescription = \"A build.\"\n";

/// Renames `text` over `path` after `delay`, so a sweep of delays lands one save mid-request.
fn save_after(path: PathBuf, text: String, delay: Duration) -> std::thread::JoinHandle<()> {
    let staged = path.parent().unwrap().with_file_name("staged.md");
    std::fs::write(&staged, text).unwrap();
    let start = Instant::now();
    std::thread::spawn(move || {
        while start.elapsed() < delay {
            std::hint::spin_loop();
        }
        std::fs::rename(staged, path).unwrap();
    })
}

/// A task file as a person might write it in nvim.
fn task_text(id: &str, status: &str) -> String {
    format!(
        "---\nid: {id}\ncreated: 2026-11-15T09:12:00Z\ntitle: By hand\nstatus: {status}\n---\n\
         Written by hand.\n"
    )
}

#[test]
fn task_add_fills_in_the_task_and_get_and_list_find_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let task = add(
        &mut client,
        json!({"title": "Write the docs", "body": "All of them.\n"}),
    );

    let id = task["id"].as_str().unwrap();
    assert_eq!(id.len(), 26, "not a ULID: {id}");
    assert_eq!(file(&task), daemon.vault().join(format!("tasks/{id}.md")));
    assert!(file(&task).is_file());
    let created = task["created"].as_str().unwrap();
    assert!(created.len() == 20 && created.ends_with('Z'), "{created}");
    assert_eq!(
        task,
        json!({
            "id": id, "file": task["file"], "created": created, "title": "Write the docs",
            "status": "open", "source": null, "external_id": null, "key": null, "links": [],
            "url": null, "upstream": null, "repo": null, "worktree": null, "category": null,
            "triage": null, "tags": [], "priority": "normal", "plan": null, "parent": null,
            "blocked_by": [], "claimed_by": null, "claimed_at": null, "locked": [],
            "request": null, "comments": [], "replies": [], "body": "All of them.\n",
            "needs_triage": true, "blocked": false, "archived": false,
        })
    );
    let mut got = task.clone();
    got["research"] = json!(null);
    got["documents"] = json!([]);
    assert_eq!(client.ok("task.get", json!({"id": id})), got);

    let mut entry = task.clone();
    let fields = entry.as_object_mut().unwrap();
    fields.remove("body");
    fields.remove("replies");
    fields.insert("research".into(), json!(false));
    assert_eq!(client.ok("task.list", json!({})), json!([entry]));
}

#[test]
fn task_add_locks_the_status_and_category_a_person_gives() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let by_person = add(
        &mut client,
        json!({"title": "t", "status": "doing", "category": "review"}),
    );
    let by_claude = add(
        &mut client,
        json!({"title": "t", "category": "review", "triage": {"by": "claude"}}),
    );
    let by_model = add(
        &mut client,
        json!({"title": "t", "category": "review",
               "triage": {"by": "model", "confidence": 0.4}}),
    );

    assert_eq!(
        by_person["triage"],
        json!({"by": "person", "confidence": null})
    );
    assert_eq!(by_person["locked"], json!(["status", "category"]));
    assert_eq!(by_claude["locked"], json!(["category"]));
    assert_eq!(by_model["locked"], json!([]));
    assert_eq!(by_model["needs_triage"], true);
    assert_eq!(by_claude["needs_triage"], false);
}

#[test]
fn task_add_resolves_its_worktree_and_derives_the_repo() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();

    let task = add(
        &mut client,
        json!({"title": "t", "worktree": repo.path.join("lib")}),
    );
    let named = add(
        &mut client,
        json!({"title": "t", "worktree": repo.path, "repo": "acme/other"}),
    );

    assert_eq!(task["worktree"], repo.worktree());
    assert_eq!(task["repo"], "acme/shop");
    assert_eq!(named["repo"], "acme/other");
    let outside = tempfile::tempdir().unwrap();
    assert_eq!(
        client.error_code(
            "task.add",
            json!({"title": "t", "worktree": outside.path()})
        ),
        -32003
    );
}

#[test]
fn task_add_checks_its_ids_pairs_and_category() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::write(vault.join("categories.toml"), CATEGORIES).unwrap();
    });
    let mut client = daemon.client();
    add(
        &mut client,
        json!({"title": "t", "source": "github", "external_id": "1"}),
    );

    for (params, code) in [
        (
            json!({"title": "t", "source": "github", "external_id": "1"}),
            -32010,
        ),
        (json!({"title": "t", "source": "github"}), -32602),
        (json!({"title": "t", "external_id": "1"}), -32602),
        (json!({"title": "t", "category": "chores"}), -32602),
        (json!({"title": "t", "status": "blocked"}), -32602),
        (json!({"title": "t", "blocked_by": ["01MISSING"]}), -32001),
        (json!({"title": "t", "plan": "missing"}), -32001),
        (json!({"body": "no title"}), -32602),
    ] {
        assert_eq!(
            client.error_code("task.add", params.clone()),
            code,
            "{params}"
        );
    }
    assert_eq!(
        client.ok("task.list", json!({})).as_array().unwrap().len(),
        1
    );
}

#[test]
fn task_upsert_creates_once_and_then_changes_only_what_moved() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let params = github(
        "9876543210",
        json!({"url": "https://example.com/pull/412", "upstream": "open",
               "category": "review", "tags": ["review_requested"], "priority": "high",
               "body": "From the source.\n"}),
    );

    let first = upsert(&mut client, params.clone());
    let again = upsert(&mut client, params.clone());

    assert_eq!(first["created"], true);
    assert_eq!(first["changed"], json!([]));
    let task = &first["task"];
    assert_eq!(
        (
            &task["status"],
            &task["category"],
            &task["triage"],
            &task["priority"],
            &task["body"]
        ),
        (
            &json!("open"),
            &json!("review"),
            &json!({"by": "rule", "confidence": null}),
            &json!("high"),
            &json!("From the source.\n")
        )
    );
    assert_eq!(
        again,
        json!({"created": false, "changed": [], "task": task})
    );
    assert_eq!(
        client.ok("task.list", json!({})).as_array().unwrap().len(),
        1
    );

    let mut closed = params;
    closed["upstream"] = json!("closed");
    closed["tags"] = json!(["merged"]);
    let done = upsert(&mut client, closed);
    assert_eq!(done["changed"], json!(["status", "upstream", "tags"]));
    assert_eq!(done["task"]["status"], "done");
    assert_eq!(done["task"]["tags"], json!(["review_requested", "merged"]));
}

#[test]
fn task_upsert_leaves_a_status_and_category_locked_by_task_set() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let created = upsert(&mut client, github("1", json!({"upstream": "open"})));
    let id = &created["task"]["id"];
    // Setting the value it already has still locks it.
    let set = client.ok(
        "task.set",
        json!({"id": id, "status": "open", "category": "ci"}),
    );
    assert_eq!(set["locked"], json!(["status", "category"]));

    let after = upsert(
        &mut client,
        github("1", json!({"upstream": "closed", "category": "review"})),
    );

    assert_eq!(after["changed"], json!(["upstream"]));
    assert_eq!(after["task"]["status"], "open");
    assert_eq!(after["task"]["category"], "ci");
}

#[test]
fn task_upsert_announces_a_draft_leaving_draft_without_moving_status() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    upsert(&mut client, github("1", json!({"upstream": "draft"})));
    client.ok("subscribe", json!({}));

    let ready = upsert(&mut client, github("1", json!({"upstream": "open"})));

    assert_eq!(ready["changed"], json!(["upstream"]));
    assert_eq!(ready["task"]["status"], "open");
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["changed"], json!(["upstream"]));
}

#[test]
fn task_upsert_marks_a_merged_pull_request_done() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    upsert(&mut client, github("1", json!({"upstream": "open"})));

    let merged = upsert(&mut client, github("1", json!({"upstream": "merged"})));

    assert_eq!(merged["changed"], json!(["status", "upstream"]));
    assert_eq!(merged["task"]["status"], "done");
    assert_eq!(merged["task"]["upstream"], "merged");
}

#[test]
fn task_upsert_rejects_a_category_outside_the_file() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::write(vault.join("categories.toml"), CATEGORIES).unwrap();
    });
    let mut client = daemon.client();

    assert_eq!(
        client.error_code("task.upsert", github("1", json!({"category": "chores"}))),
        -32602
    );
    assert_eq!(client.ok("task.list", json!({})), json!([]));
}

#[test]
fn task_upsert_of_a_pair_in_two_files_names_both() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("tasks")).unwrap();
        for id in ["01A", "01B"] {
            let text = task_text(id, "open").replace(
                "status: open\n",
                "status: open\nsource: github\nexternal_id: \"1\"\n",
            );
            std::fs::write(vault.join(format!("tasks/{id}.md")), text).unwrap();
        }
    });
    let mut client = daemon.client();

    let error = client
        .call("task.upsert", github("1", json!({})))
        .unwrap_err();

    assert_eq!(error["code"], -32002);
    let message = error["message"].as_str().unwrap();
    for id in ["01A", "01B"] {
        assert!(message.contains(&format!("tasks/{id}.md")), "{message}");
    }
}

#[test]
fn task_upsert_with_a_key_joins_the_task_another_source_made() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let key = "github:acme/shop#412";

    let first = upsert(
        &mut client,
        json!({"source": "github", "external_id": "n1", "key": key, "title": "From GitHub",
               "upstream": "open", "category": "review"}),
    );
    let joined = upsert(
        &mut client,
        json!({"source": "mail", "external_id": "m1", "key": key, "title": "From mail",
               "upstream": "closed", "category": "ci", "tags": ["mail"]}),
    );

    assert_eq!(joined["created"], false);
    let task = &joined["task"];
    assert_eq!(task["id"], first["task"]["id"]);
    assert_eq!(
        (&task["source"], &task["external_id"], &task["key"]),
        (&json!("github"), &json!("n1"), &json!(key))
    );
    assert_eq!(
        task["links"],
        json!([{"source": "mail", "external_id": "m1"}])
    );
    assert_eq!(task["title"], "From mail");
    assert_eq!(task["upstream"], "closed");
    assert_eq!(task["status"], "done");
    assert_eq!(
        task["category"], "review",
        "a rule replaced another rule's category"
    );
    assert_eq!(task["tags"], json!(["mail"]));
    assert_eq!(
        client
            .ok("task.list", json!({"status": ["done"]}))
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Found again through its link, without the key.
    let by_link = upsert(
        &mut client,
        json!({"source": "mail", "external_id": "m1", "title": "From mail", "upstream": "open"}),
    );
    assert_eq!(by_link["task"]["id"], first["task"]["id"]);
    assert_eq!(by_link["task"]["upstream"], "open");

    // A linked pair counts as taken.
    assert_eq!(
        client.error_code(
            "task.add",
            json!({"title": "t", "source": "mail", "external_id": "m1"})
        ),
        -32010
    );
}

#[test]
fn task_upsert_without_a_key_from_a_new_source_makes_its_own_task() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let first = upsert(
        &mut client,
        json!({"source": "github", "external_id": "n1", "key": "github:acme/shop#412",
               "title": "t"}),
    );

    let other = upsert(
        &mut client,
        json!({"source": "mail", "external_id": "m1", "title": "t"}),
    );

    assert_eq!(other["created"], true);
    assert_ne!(other["task"]["id"], first["task"]["id"]);
}

#[test]
fn task_set_writes_only_the_fields_given_and_locks_status_and_category() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut client = daemon.client();
    let blocker = add(&mut client, json!({"title": "blocker"}));
    let task = add(
        &mut client,
        json!({"title": "t", "body": "Kept.\n", "tags": ["a"], "url": "https://x"}),
    );
    let id = &task["id"];

    let set = client.ok(
        "task.set",
        json!({"id": id, "title": "Renamed", "tags": ["b"], "url": null, "priority": "urgent",
               "worktree": repo.path, "blocked_by": [blocker["id"]],
               "category": "ci", "triage": {"by": "model", "confidence": 0.9}}),
    );

    assert_eq!(set["title"], "Renamed");
    assert_eq!(set["tags"], json!(["b"]));
    assert_eq!(set["url"], Value::Null);
    assert_eq!(set["priority"], "urgent");
    assert_eq!(set["worktree"], repo.worktree());
    assert_eq!(set["repo"], "acme/shop");
    assert_eq!(set["body"], "Kept.\n");
    assert_eq!(set["blocked"], true);
    assert_eq!(
        set["locked"],
        json!([]),
        "a model triage locked the category"
    );
    let mut got = client.ok("task.get", json!({"id": id}));
    for field in ["research", "documents"] {
        got.as_object_mut().unwrap().remove(field);
    }
    assert_eq!(got, set);

    let cleared = client.ok("task.set", json!({"id": id, "category": null}));
    assert_eq!(
        (&cleared["category"], &cleared["triage"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(cleared["locked"], json!([]), "a clear locked the category");

    client.ok("task.set", json!({"id": blocker["id"], "status": "done"}));
    assert_eq!(client.ok("task.get", json!({"id": id}))["blocked"], false);

    for params in [
        json!({"id": id, "status": "blocked"}),
        json!({"id": id, "parent": id}),
        json!({"id": id, "triage": {"by": "person"}, "category": null}),
    ] {
        assert!(
            [-32602, -32001].contains(&client.error_code("task.set", params.clone())),
            "{params}"
        );
    }
    assert_eq!(
        client.error_code("task.set", json!({"id": "01MISSING"})),
        -32001
    );
    assert_eq!(
        client.error_code("task.set", json!({"id": id, "blocked_by": ["01MISSING"]})),
        -32001
    );
}

#[test]
fn task_claim_is_held_by_one_and_released_by_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t"}));
    let id = &task["id"];

    let claimed = client.ok("task.claim", json!({"id": id, "by": "claude-1@/src/a"}));
    assert_eq!(claimed["claimed_by"], "claude-1@/src/a");
    assert_eq!(claimed["status"], "doing");
    assert_eq!(claimed["locked"], json!(["status"]));
    let at = claimed["claimed_at"].as_str().unwrap();
    assert!(at.len() == 20 && at.ends_with('Z'), "{at}");

    let mut events = daemon.client();
    events.ok("subscribe", json!({}));
    assert_eq!(
        client.ok("task.claim", json!({"id": id, "by": "claude-1@/src/a"})),
        claimed
    );
    events.no_event();

    let error = client
        .call("task.claim", json!({"id": id, "by": "claude-2@/src/b"}))
        .unwrap_err();
    assert_eq!(error["code"], -32006);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("claude-1@/src/a"),
        "{error}"
    );
    assert_eq!(
        client.error_code("task.release", json!({"id": id, "by": "claude-2@/src/b"})),
        -32006
    );

    let released = client.ok("task.release", json!({"id": id, "by": "claude-1@/src/a"}));
    assert_eq!(
        (
            &released["claimed_by"],
            &released["claimed_at"],
            &released["status"]
        ),
        (&Value::Null, &Value::Null, &json!("open"))
    );
    assert_eq!(client.ok("task.release", json!({"id": id})), released);

    client.ok("task.claim", json!({"id": id, "by": "claude-2@/src/b"}));
    let forced = client.ok("task.release", json!({"id": id}));
    assert_eq!(forced["claimed_by"], Value::Null);

    client.ok("task.claim", json!({"id": id, "by": "claude-2@/src/b"}));
    let done = client.ok("task.set", json!({"id": id, "status": "done"}));
    assert_eq!(
        (&done["claimed_by"], &done["claimed_at"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(
        client.error_code("task.claim", json!({"id": id, "by": "claude-1@/src/a"})),
        -32012
    );
}

#[test]
fn task_claim_of_a_blocked_task_fails_naming_each_open_blocker() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let schema = add(&mut client, json!({"title": "Schema"}));
    client.ok("task.claim", json!({"id": schema["id"], "by": "alice"}));
    let done = add(
        &mut client,
        json!({"title": "Done already", "status": "done"}),
    );
    let task = add(
        &mut client,
        json!({"title": "t", "blocked_by": [schema["id"], done["id"]]}),
    );

    let error = client
        .call("task.claim", json!({"id": task["id"], "by": "bob"}))
        .unwrap_err();

    assert_eq!(error["code"], -32014);
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(schema["id"].as_str().unwrap()),
        "{message}"
    );
    assert!(message.contains("Schema"), "{message}");
    assert!(message.contains("alice"), "{message}");
    assert!(!message.contains(done["id"].as_str().unwrap()), "{message}");
}

#[test]
fn task_claim_blocked_comes_after_closed_and_before_someone_elses_claim() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add(&mut client, json!({"title": "Blocker"}));
    let dropped = add(
        &mut client,
        json!({"title": "t", "status": "dropped", "blocked_by": [blocker["id"]]}),
    );
    let held = add(
        &mut client,
        json!({"title": "t", "blocked_by": [blocker["id"]]}),
    );
    client.ok(
        "task.claim",
        json!({"id": held["id"], "by": "carol", "force": true}),
    );

    let closed = client.error_code("task.claim", json!({"id": dropped["id"], "by": "bob"}));
    let blocked = client.error_code("task.claim", json!({"id": held["id"], "by": "bob"}));

    assert_eq!(closed, -32012);
    assert_eq!(blocked, -32014);
}

#[test]
fn task_claim_with_force_takes_a_blocked_task() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add(&mut client, json!({"title": "Blocker"}));
    let task = add(
        &mut client,
        json!({"title": "t", "blocked_by": [blocker["id"]]}),
    );

    let claimed = client.ok(
        "task.claim",
        json!({"id": task["id"], "by": "anton", "force": true}),
    );

    assert_eq!(claimed["claimed_by"], "anton");
    assert_eq!(claimed["status"], "doing");
    assert_eq!(claimed["blocked"], true);
}

#[test]
fn task_list_ready_lists_open_unclaimed_unblocked_tasks_outside_unstarted_plans() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let free = add(&mut client, json!({"title": "free"}));
    let claimed = add(&mut client, json!({"title": "claimed"}));
    client.ok("task.claim", json!({"id": claimed["id"], "by": "me"}));
    add(
        &mut client,
        json!({"title": "blocked", "blocked_by": [free["id"]]}),
    );
    let done = add(&mut client, json!({"title": "done", "status": "done"}));
    let after_done = add(
        &mut client,
        json!({"title": "after done", "blocked_by": [done["id"]]}),
    );
    client.ok(
        "plan.add",
        json!({"slug": "later", "title": "Later",
                                 "steps": [{"title": "proposed step"}]}),
    );
    let started = client.ok(
        "plan.add",
        json!({"slug": "now", "title": "Now",
                                               "steps": [{"title": "started step"}]}),
    );
    client.ok("plan.start", json!({"slug": "now"}));

    let ready = client.ok("task.list", json!({"ready": true}));

    assert_eq!(
        ids(&ready),
        [
            free["id"].as_str().unwrap(),
            after_done["id"].as_str().unwrap(),
            started["tree"][0]["id"].as_str().unwrap(),
        ]
    );
}

#[test]
fn task_unblocked_is_sent_when_a_blocker_is_deleted_by_hand() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add(&mut client, json!({"title": "Blocker"}));
    let task = add(
        &mut client,
        json!({"title": "t", "blocked_by": [blocker["id"]]}),
    );
    client.ok("subscribe", json!({}));

    std::fs::remove_file(file(&blocker)).unwrap();

    let changed = client.event();
    let unblocked = client.event();
    assert_eq!(changed["method"], "task.changed");
    assert_eq!(changed["params"]["deleted"], true);
    assert_eq!(unblocked["method"], "task.unblocked");
    assert_eq!(unblocked["params"]["id"], task["id"]);
    client.no_event();
}

#[test]
fn task_release_locks_the_status_only_when_it_moves_it() {
    const ID: &str = "01JD2F8K6T3W9Q4N7B5X0C1M2P";
    let daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("tasks")).unwrap();
        let text =
            task_text(ID, "open").replace("status: open\n", "status: open\nclaimed_by: me\n");
        std::fs::write(vault.join(format!("tasks/{ID}.md")), text).unwrap();
    });
    let mut client = daemon.client();

    let released = client.ok("task.release", json!({"id": ID}));

    assert_eq!(released["claimed_by"], Value::Null);
    assert_eq!(released["locked"], json!([]));
}

#[test]
fn task_claim_race_has_one_winner() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let tasks: Vec<Value> = (0..20)
        .map(|_| add(&mut client, json!({"title": "t"}))["id"].clone())
        .collect();

    let racers: Vec<_> = (0..2)
        .map(|n| {
            let mut client = daemon.client();
            let tasks = tasks.clone();
            std::thread::spawn(move || {
                tasks
                    .iter()
                    .filter(|id| {
                        client
                            .call("task.claim", json!({"id": id, "by": format!("racer-{n}")}))
                            .is_ok()
                    })
                    .count()
            })
        })
        .collect();
    let wins: usize = racers.into_iter().map(|r| r.join().unwrap()).sum();

    assert_eq!(wins, tasks.len());
}

#[test]
fn task_claim_never_lands_on_a_claim_saved_by_hand_while_it_ran() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    for step in 0..150 {
        let task = add(&mut client, json!({"title": "t"}));
        let text = std::fs::read_to_string(file(&task)).unwrap();
        let by_hand = text.replace("claimed_by: null", "claimed_by: other") + "Saved by hand.\n";
        let save = save_after(file(&task), by_hand, Duration::from_micros(step * 20));

        let claim = client.call("task.claim", json!({"id": task["id"], "by": "me"}));

        save.join().unwrap();
        if let Err(error) = &claim {
            assert_eq!(error["code"], -32006, "{error}");
        }
        let text = std::fs::read_to_string(file(&task)).unwrap();
        // A save in the instant between the write's mtime check and its rename is lost whole.
        assert!(
            text.contains("claimed_by: other") || !text.contains("Saved by hand."),
            "step {step}: {text}"
        );
    }
}

#[test]
fn task_set_rechecks_a_task_saved_by_hand_while_it_ran() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    for step in 0..150 {
        let task = add(&mut client, json!({"title": "t", "category": "ci"}));
        let text = std::fs::read_to_string(file(&task)).unwrap();
        let by_hand = text
            .replace("category: ci", "category: null")
            .replace("triage:\n  by: person\n  confidence: null", "triage: null");
        let save = save_after(file(&task), by_hand, Duration::from_micros(step * 20));

        let set = client.call(
            "task.set",
            json!({"id": task["id"], "triage": {"by": "claude"}}),
        );

        save.join().unwrap();
        match set {
            Ok(task) => assert_eq!(task["category"], "ci", "step {step}: {task}"),
            Err(error) => assert_eq!(error["code"], -32602, "step {step}: {error}"),
        }
    }
}

#[test]
fn task_reply_appends_a_stamped_reply() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "body": "Kept.\n"}));

    let replied = client.ok(
        "task.reply",
        json!({"id": task["id"], "author": "claude", "body": "Started."}),
    );

    let reply = &replied["replies"][0];
    assert_eq!(
        (&reply["author"], &reply["body"]),
        (&json!("claude"), &json!("Started."))
    );
    assert!(reply["at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(replied["body"], "Kept.\n");
}

#[test]
fn task_request_sets_a_request_and_task_set_clears_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "review"}));
    let id = &task["id"];
    client.ok("subscribe", json!({}));

    let asked = client.ok(
        "task.request",
        json!({"id": id, "by": "anton", "body": "research this"}),
    );

    let at = asked["request"]["at"].as_str().unwrap();
    assert!(at.len() == 20 && at.ends_with('Z'), "{at}");
    assert_eq!(
        asked["request"],
        json!({"by": "anton", "at": at, "body": "research this"})
    );
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["changed"], json!(["request"]));
    let event = client.event();
    assert_eq!(event["method"], "task.requested");
    assert_eq!(event["params"], asked);
    client.no_event();
    let text = std::fs::read_to_string(file(&task)).unwrap();
    assert!(text.contains("request:\n  by: anton\n"), "{text}");

    let again = client.ok("task.request", json!({"id": id, "by": "nvim"}));
    assert_eq!(again["request"]["by"], "nvim");
    assert_eq!(again["request"]["body"], "");
    assert_eq!(client.event()["method"], "task.changed");
    assert_eq!(client.event()["params"], again);

    let listed = client.ok("task.list", json!({"requested": true}));
    assert_eq!(ids(&listed), [id.as_str().unwrap()]);
    assert_eq!(listed[0]["request"], again["request"]);
    assert_eq!(
        client.ok("task.list", json!({"requested": false})),
        json!([])
    );

    assert_eq!(
        client.error_code(
            "task.set",
            json!({"id": id, "request": {"by": "me", "at": at, "body": ""}})
        ),
        -32602
    );
    let cleared = client.ok("task.set", json!({"id": id, "request": null}));
    assert_eq!(cleared["request"], json!(null));
    assert_eq!(client.event()["params"]["changed"], json!(["request"]));
    client.no_event();
    assert_eq!(
        client.ok("task.list", json!({"requested": true})),
        json!([])
    );
    assert_eq!(
        client.error_code("task.request", json!({"id": "nope", "by": "anton"})),
        -32001
    );
}

/// A task with a research file, `## Found\n\n_scout, <at>_\n\nIn the cart.\n\nOnly on CI.\n`, whose
/// line 5 is `In the cart.` and line 7 is `Only on CI.`.
fn researched(client: &mut Client) -> Value {
    let task = add(client, json!({"title": "t", "category": "review"}));
    client.ok(
        "task.research",
        json!({"id": task["id"], "author": "scout", "heading": "Found",
               "body": "In the cart.\n\nOnly on CI."}),
    );
    task
}

fn comment(client: &mut Client, id: &Value, body: &str, line: u32, snippet: &str) -> Value {
    client.ok(
        "task.comment",
        json!({"id": id, "by": "person", "body": body, "start": line, "end": line,
               "snippet": snippet}),
    )
}

#[test]
fn task_comment_is_stored_and_announced() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let id = &task["id"];
    client.ok("subscribe", json!({}));

    let commented = comment(&mut client, id, "Which cart?", 5, "In the cart.\n");

    let stored = &commented["comments"][0];
    let comment_id = stored["id"].as_str().unwrap();
    assert_eq!(comment_id.len(), 26, "not a ULID: {comment_id}");
    let at = stored["at"].as_str().unwrap();
    assert!(at.len() == 20 && at.ends_with('Z'), "{at}");
    assert_eq!(
        *stored,
        json!({"id": comment_id, "by": "person", "at": at, "body": "Which cart?",
               "start": 5, "end": 5, "snippet": "In the cart.\n"})
    );
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["changed"], json!(["comments"]));
    let event = client.event();
    assert_eq!(event["method"], "task.commented");
    assert_eq!(event["params"]["id"], *id);
    assert_eq!(event["params"]["comments"], commented["comments"]);
    assert_eq!(event["params"]["comment"], *stored);
    client.no_event();
    let text = std::fs::read_to_string(file(&task)).unwrap();
    assert!(text.contains("comments:\n- id: "), "{text}");
}

#[test]
fn task_comment_keeps_two_and_comment_done_clears_one() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let id = &task["id"];
    let first = comment(&mut client, id, "Which cart?", 5, "In the cart.\n");
    let first_id = first["comments"][0]["id"].clone();

    let both = comment(&mut client, id, "Which CI?", 7, "Only on CI.\n");

    let bodies: Vec<_> = both["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["Which cart?", "Which CI?"]);
    let listed = client.ok("task.list", json!({"commented": true}));
    assert_eq!(ids(&listed), [id.as_str().unwrap()]);
    assert_eq!(
        client.ok("task.list", json!({"commented": false})),
        json!([])
    );

    client.ok("subscribe", json!({}));
    let done = client.ok("task.comment_done", json!({"id": id, "comment": first_id}));

    assert_eq!(done["comments"].as_array().unwrap().len(), 1);
    assert_eq!(done["comments"][0]["body"], "Which CI?");
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["changed"], json!(["comments"]));
    client.no_event();
    assert_eq!(
        client.error_code("task.comment_done", json!({"id": id, "comment": first_id})),
        -32001
    );
}

#[test]
fn task_comment_refuses_an_empty_body_or_snippet_and_a_task_without_research() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let bare = add(&mut client, json!({"title": "bare"}));

    for (id, body, snippet) in [
        (&task["id"], "", "In the cart.\n"),
        (&task["id"], "Why?", ""),
        (&bare["id"], "Why?", "In the cart.\n"),
    ] {
        let code = client.error_code(
            "task.comment",
            json!({"id": id, "by": "person", "body": body, "start": 5, "end": 5,
                   "snippet": snippet}),
        );

        assert_eq!(code, -32602, "body {body:?}, snippet {snippet:?}");
    }
    assert_eq!(
        client.ok("task.get", json!({"id": task["id"]}))["comments"],
        json!([])
    );
}

#[test]
fn task_comment_moves_with_its_snippet_and_drifts_when_its_lines_change() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let id = &task["id"];
    comment(&mut client, id, "Which cart?", 5, "In the cart.\n");
    let research = daemon
        .vault()
        .join(format!("research/{}.md", id.as_str().unwrap()));
    let text = std::fs::read_to_string(&research).unwrap();

    std::fs::write(&research, format!("## Summary\n\nShort.\n\n{text}")).unwrap();
    let moved = client.ok("task.get", json!({"id": id}))["comments"][0].clone();
    std::fs::write(&research, text.replace("In the cart.", "In the basket.")).unwrap();
    let changed = client.ok("task.get", json!({"id": id}))["comments"][0].clone();
    std::fs::write(&research, format!("{text}\nIn the cart.\n")).unwrap();
    let repeated = client.ok("task.get", json!({"id": id}))["comments"][0].clone();

    assert_eq!(
        (&moved["start"], &moved["end"], &moved["state"]),
        (&json!(9), &json!(9), &json!("ok"))
    );
    assert_eq!(
        (&changed["start"], &changed["end"], &changed["state"]),
        (&json!(5), &json!(5), &json!("drifted"))
    );
    assert_eq!(repeated["state"], "drifted");
    let stored = std::fs::read_to_string(file(&task)).unwrap();
    assert!(!stored.contains("state"), "{stored}");
    assert!(stored.contains("start: 5\n"), "{stored}");
}

#[test]
fn task_research_edit_replaces_the_one_occurrence_and_announces_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let id = task["id"].as_str().unwrap();
    let research = daemon.vault().join(format!("research/{id}.md"));
    let before = std::fs::read_to_string(&research).unwrap();
    client.ok("subscribe", json!({}));

    let edited = client.ok(
        "task.research_edit",
        json!({"id": id, "old": "In the cart.", "new": "In the cart, when it is empty."}),
    );

    let after = before.replace("In the cart.", "In the cart, when it is empty.");
    assert_eq!(std::fs::read_to_string(&research).unwrap(), after);
    assert_eq!(edited["research"]["text"], after);
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["id"], id);
    assert_eq!(event["params"]["changed"], json!(["research"]));
    client.no_event();
}

#[test]
fn task_research_edit_refuses_a_missing_or_repeated_old_and_leaves_the_file_alone() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let id = task["id"].as_str().unwrap();
    let research = daemon.vault().join(format!("research/{id}.md"));
    let before = std::fs::read_to_string(&research).unwrap();
    let bare = add(&mut client, json!({"title": "bare"}));
    client.ok("subscribe", json!({}));

    let codes: Vec<_> = [
        (id, "In the basket."),
        (id, "\n\n"),
        (id, ""),
        (bare["id"].as_str().unwrap(), "In the cart."),
    ]
    .into_iter()
    .map(|(id, old)| {
        client.error_code(
            "task.research_edit",
            json!({"id": id, "old": old, "new": "x"}),
        )
    })
    .collect();

    assert_eq!(codes, [-32602, -32602, -32602, -32602]);
    assert_eq!(std::fs::read_to_string(&research).unwrap(), before);
    client.no_event();
}

#[test]
fn task_research_appends_a_section_to_the_research_file() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "review"}));
    let id = task["id"].as_str().unwrap();
    client.ok("subscribe", json!({}));

    let first = client.ok(
        "task.research",
        json!({"id": id, "author": "scout", "heading": "Where it fails",
               "body": "In the cart.\n\nOnly on CI."}),
    );

    let research = daemon.vault().join(format!("research/{id}.md"));
    assert_eq!(first["research"]["file"], research.to_str().unwrap());
    let text = first["research"]["text"].as_str().unwrap();
    let at = &text["## Where it fails\n\n_scout, ".len()..][..20];
    assert!(at.ends_with('Z'), "{text}");
    let section = format!("## Where it fails\n\n_scout, {at}_\n\nIn the cart.\n\nOnly on CI.\n");
    assert_eq!(text, section);
    assert_eq!(std::fs::read_to_string(&research).unwrap(), section);
    assert_eq!(first["id"], id);
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["id"], id);
    assert_eq!(event["params"]["file"], task["file"]);
    assert_eq!(event["params"]["changed"], json!(["research"]));
    client.no_event();

    let second = client.ok(
        "task.research",
        json!({"id": id, "author": "claude", "body": "Fixed upstream.\n"}),
    );
    let text = second["research"]["text"].as_str().unwrap();
    let added = text.strip_prefix(&format!("{section}\n## ")).unwrap();
    let (heading, rest) = added.split_once("\n\n_claude, ").unwrap();
    assert_eq!(rest, format!("{heading}_\n\nFixed upstream.\n"));
    assert_eq!(client.event()["params"]["changed"], json!(["research"]));
    client.no_event();

    assert_eq!(
        client.ok("task.get", json!({"id": id}))["research"],
        second["research"]
    );
    assert_eq!(client.ok("task.list", json!({}))[0]["research"], true);
    assert_eq!(
        client.error_code(
            "task.research",
            json!({"id": "nope", "author": "scout", "body": "b"})
        ),
        -32001
    );
    assert_eq!(
        client.error_code(
            "task.research",
            json!({"id": id, "author": "scout", "body": "b", "heading": "two\nlines"})
        ),
        -32602
    );
}

#[test]
fn task_watcher_announces_a_research_file_edited_by_hand() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "review"}));
    let id = task["id"].as_str().unwrap();
    client.ok("subscribe", json!({}));
    let dir = daemon.vault().join("research");

    std::fs::write(dir.join(format!("{id}.md")), "By hand.\n").unwrap();

    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["id"], id);
    assert_eq!(event["params"]["changed"], json!(["research"]));
    client.no_event();
    assert_eq!(
        client.ok("task.get", json!({"id": id}))["research"]["text"],
        "By hand.\n"
    );

    std::fs::write(dir.join("01NOTASK.md"), "Nobody's.\n").unwrap();
    client.no_event();

    std::fs::remove_file(dir.join(format!("{id}.md"))).unwrap();
    assert_eq!(client.event()["params"]["changed"], json!(["research"]));
    client.no_event();
    assert_eq!(
        client.ok("task.get", json!({"id": id}))["research"],
        json!(null)
    );
}

#[test]
fn task_watcher_knows_the_research_files_that_were_there_at_start() {
    let daemon = Daemon::start_with(|vault| {
        for dir in ["tasks", "research"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        std::fs::write(vault.join("tasks/01GOOD.md"), task_text("01GOOD", "open")).unwrap();
        std::fs::write(vault.join("research/01GOOD.md"), "Found before.\n").unwrap();
    });
    let mut client = daemon.client();
    client.ok("subscribe", json!({}));
    let research = daemon.vault().join("research/01GOOD.md");

    std::fs::write(&research, "Found before.\n").unwrap();
    client.no_event();

    std::fs::remove_file(&research).unwrap();
    let event = client.event();
    assert_eq!(event["params"]["id"], "01GOOD");
    assert_eq!(event["params"]["changed"], json!(["research"]));
    client.no_event();
}

/// A task with a document `design`, whose line 5 is `Keep the cart.` and line 7 is `Drop the tax.`.
fn designed(client: &mut Client) -> Value {
    let task = add(client, json!({"title": "t", "category": "review"}));
    client.ok(
        "document.append",
        json!({"owner": task["id"], "name": "design", "author": "scout", "heading": "Shape",
               "body": "Keep the cart.\n\nDrop the tax."}),
    );
    task
}

#[test]
fn document_append_writes_a_section_to_a_named_document_of_a_task() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "review"}));
    let id = task["id"].as_str().unwrap();
    client.ok("subscribe", json!({}));

    let written = client.ok(
        "document.append",
        json!({"owner": id, "name": "design", "author": "scout", "heading": "Shape",
               "body": "Keep the cart."}),
    );

    let path = daemon
        .vault()
        .join(format!("documents/tasks/{id}/design.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("## Shape\n\n_scout, "), "{text}");
    assert!(text.ends_with("_\n\nKeep the cart.\n"), "{text}");
    assert_eq!(written["owner"], id);
    assert_eq!(written["name"], "design");
    assert_eq!(written["file"], path.to_str().unwrap());
    assert_eq!(written["text"], text);
    assert_eq!(written["archived"], false);
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["id"], id);
    assert_eq!(event["params"]["changed"], json!(["document:design"]));
    client.no_event();
    assert_eq!(
        client.ok("document.get", json!({"owner": id, "name": "design"})),
        written
    );
}

#[test]
fn document_edit_replaces_the_one_occurrence_and_announces_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);
    client.ok("subscribe", json!({}));
    let edit = |old: &str| {
        json!({
            "owner": task["id"],
            "name": "design",
            "old": old,
            "new": "Keep the basket.",
        })
    };

    let edited = client.ok("document.edit", edit("Keep the cart."));
    let gone = client.error_code("document.edit", edit("Keep the cart."));

    let text = edited["text"].as_str().unwrap();
    assert!(text.contains("Keep the basket."), "{text}");
    assert_eq!(std::fs::read_to_string(file(&edited)).unwrap(), text);
    assert_eq!(gone, -32602);
    assert_eq!(
        client.event()["params"]["changed"],
        json!(["document:design"])
    );
    client.no_event();
}

#[test]
fn document_named_research_is_the_tasks_research_file() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "review"}));
    let id = task["id"].as_str().unwrap();
    client.ok("subscribe", json!({}));

    let written = client.ok(
        "document.append",
        json!({"owner": id, "name": "research", "author": "scout", "body": "In the cart."}),
    );

    let path = daemon.vault().join(format!("research/{id}.md"));
    assert_eq!(written["file"], path.to_str().unwrap());
    assert_eq!(client.event()["params"]["changed"], json!(["research"]));
    let got = client.ok("task.get", json!({"id": id}));
    assert_eq!(
        got["research"],
        json!({"file": path, "text": written["text"]})
    );
}

#[test]
fn task_get_lists_documents_and_returns_only_research_in_full() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);

    let without = client.ok("task.get", json!({"id": task["id"]}));
    client.ok(
        "task.research",
        json!({"id": task["id"], "author": "scout", "body": "In the cart."}),
    );
    let with = client.ok("task.get", json!({"id": task["id"]}));

    assert_eq!(names(&without), ["design"]);
    assert_eq!(without["research"], Value::Null);
    assert_eq!(names(&with), ["design", "research"]);
    assert!(!with.to_string().contains("Keep the cart."), "{with}");
}

#[test]
fn document_methods_refuse_a_name_that_could_leave_its_directory_or_clash() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);
    let id = &task["id"];
    client.ok("subscribe", json!({}));

    for name in [
        "",
        ".",
        "..",
        "../design",
        "a/b",
        "/etc/x",
        "a\\b",
        ".hidden",
        "design.md",
        "Design",
        "a\0b",
    ] {
        for (method, params) in [
            ("document.append", json!({"author": "scout", "body": "b"})),
            ("document.edit", json!({"old": "Keep", "new": "Drop"})),
            ("document.get", json!({})),
            (
                "document.comment",
                json!({"by": "person", "body": "b", "start": 5, "end": 5, "snippet": "s"}),
            ),
            ("document.comment_done", json!({"comment": "01X"})),
        ] {
            let mut params = params;
            params["owner"] = id.clone();
            params["name"] = json!(name);

            assert_eq!(
                client.error_code(method, params),
                -32602,
                "{method} {name:?}"
            );
        }
    }

    client.no_event();
    let got = client.ok("task.get", json!({"id": id}));
    assert_eq!(names(&got), ["design"]);
}

#[test]
fn document_methods_refuse_an_owner_or_a_document_that_is_not_there() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);

    for (owner, name) in [
        (json!("nope"), "design"),
        (json!("../tasks"), "design"),
        (task["id"].clone(), "plan"),
        (task["id"].clone(), "research"),
    ] {
        let code = client.error_code("document.get", json!({"owner": owner, "name": name}));

        assert_eq!(code, -32001, "{owner} {name}");
    }
}

#[test]
fn task_with_an_id_that_is_no_plain_file_name_has_no_documents() {
    let outside = tempfile::tempdir().unwrap();
    let absolute = outside.path().join("task").to_str().unwrap().to_owned();
    for id in ["../../../outside", "../../outside", &absolute, "a/b", ".."] {
        let daemon = Daemon::start_with(|vault| {
            std::fs::create_dir_all(vault.join("tasks")).unwrap();
            std::fs::write(vault.join("tasks/hand.md"), task_text(id, "open")).unwrap();
            // The research path of `../../outside`, which must not be read.
            std::fs::write(vault.join("../outside.md"), "Not loom's.\n").unwrap();
        });
        let mut client = daemon.client();
        let remark = json!({"by": "p", "body": "b", "start": 1, "end": 1, "snippet": "s"});

        for (method, params) in [
            (
                "document.append",
                json!({"owner": id, "name": "design", "author": "a", "body": "b"}),
            ),
            (
                "document.append",
                json!({"owner": id, "name": "research", "author": "a", "body": "b"}),
            ),
            (
                "document.edit",
                json!({"owner": id, "name": "research", "old": "Not", "new": "x"}),
            ),
            ("document.get", json!({"owner": id, "name": "research"})),
            (
                "task.research",
                json!({"id": id, "author": "a", "body": "b"}),
            ),
            (
                "task.research_edit",
                json!({"id": id, "old": "Not", "new": "x"}),
            ),
            ("task.comment", with(remark, "id", id)),
            ("task.get", json!({"id": id})),
        ] {
            assert_eq!(client.error_code(method, params), -32602, "{method} {id}");
        }

        let listed = client.ok("task.list", json!({}));
        assert_eq!(listed[0]["id"], *id);
        assert_eq!(listed[0]["research"], false);
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "{id}"
        );
        assert!(!daemon.vault().join("../outside").exists(), "{id}");
        assert_eq!(
            std::fs::read_to_string(daemon.vault().join("../outside.md")).unwrap(),
            "Not loom's.\n"
        );
        let documents = daemon.vault().join("documents/tasks");
        assert_eq!(std::fs::read_dir(documents).unwrap().count(), 0, "{id}");
    }
}

fn with(mut params: Value, key: &str, value: &str) -> Value {
    params[key] = json!(value);
    params
}

#[test]
fn document_owner_that_is_both_a_task_and_a_plan_is_refused() {
    let daemon = Daemon::start_with(|vault| {
        for dir in ["tasks", "plans"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        std::fs::write(vault.join("tasks/both.md"), task_text("both", "open")).unwrap();
        std::fs::write(
            vault.join("plans/both.md"),
            "---\nslug: both\ncreated: 2026-11-15T09:00:00Z\ntitle: t\nstatus: proposed\n---\n",
        )
        .unwrap();
    });
    let mut client = daemon.client();

    let code = client.error_code(
        "document.append",
        json!({"owner": "both", "name": "design", "author": "scout", "body": "b"}),
    );

    assert_eq!(code, -32002);
}

#[test]
fn document_saved_or_deleted_by_hand_is_announced() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "review"}));
    let id = task["id"].as_str().unwrap();
    client.ok("subscribe", json!({}));
    let dir = daemon.vault().join(format!("documents/tasks/{id}"));

    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("design.md"), "By hand.\n").unwrap();
    let saved = client.event();
    client.no_event();
    std::fs::write(dir.join("Not a name.md"), "Ignored.\n").unwrap();
    client.no_event();
    std::fs::remove_file(dir.join("design.md")).unwrap();
    let deleted = client.event();
    client.no_event();

    for event in [saved, deleted] {
        assert_eq!(event["method"], "task.changed");
        assert_eq!(event["params"]["id"], id);
        assert_eq!(event["params"]["changed"], json!(["document:design"]));
    }
    let got = client.ok("task.get", json!({"id": id}));
    assert_eq!(got["documents"], json!([]));
}

#[test]
fn document_there_at_start_is_known() {
    let daemon = Daemon::start_with(|vault| {
        for dir in ["tasks", "documents/tasks/01GOOD"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        std::fs::write(vault.join("tasks/01GOOD.md"), task_text("01GOOD", "open")).unwrap();
        std::fs::write(vault.join("documents/tasks/01GOOD/design.md"), "Before.\n").unwrap();
    });
    let mut client = daemon.client();
    client.ok("subscribe", json!({}));
    let design = daemon.vault().join("documents/tasks/01GOOD/design.md");

    std::fs::write(&design, "Before.\n").unwrap();
    client.no_event();
    std::fs::write(&design, "After.\n").unwrap();

    assert_eq!(
        client.event()["params"]["changed"],
        json!(["document:design"])
    );
}

/// Comments on the line `Keep the cart.` of the document `design` of `owner`.
fn comment_on_design(client: &mut Client, owner: &Value) -> Value {
    client.ok(
        "document.comment",
        json!({"owner": owner, "name": "design", "by": "person", "body": "Why keep it?",
               "start": 5, "end": 5, "snippet": "Keep the cart.\n"}),
    )
}

#[test]
fn document_comment_is_stored_on_the_task_and_announced_with_its_document() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);
    client.ok("subscribe", json!({}));

    let commented = comment_on_design(&mut client, &task["id"]);

    let comment = &commented["comments"][0];
    assert_eq!(commented["name"], "design");
    assert_eq!(comment["document"], "design");
    assert_eq!(comment["body"], "Why keep it?");
    assert_eq!(comment["state"], "ok");
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["changed"], json!(["comments"]));
    let event = client.event();
    assert_eq!(event["method"], "task.commented");
    assert_eq!(event["params"]["id"], task["id"]);
    assert_eq!(event["params"]["comments"], json!([]));
    assert_eq!(event["params"]["comment"]["id"], comment["id"]);
    assert_eq!(event["params"]["comment"]["document"], "design");
    client.no_event();
}

#[test]
fn task_get_returns_only_comments_on_research_and_counts_the_others() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);
    let id = &task["id"];
    client.ok(
        "document.append",
        json!({"owner": id, "name": "design", "author": "scout", "body": "Keep the cart."}),
    );
    comment_on_design(&mut client, id);
    comment(&mut client, id, "Which cart?", 5, "In the cart.\n");

    let got = client.ok("task.get", json!({"id": id}));

    assert_eq!(got["comments"].as_array().unwrap().len(), 1, "{got}");
    assert_eq!(got["comments"][0]["body"], "Which cart?");
    assert_eq!(
        got["documents"],
        json!([{"name": "design", "comments": 1}, {"name": "research", "comments": 1}])
    );
    let set = client.ok("task.set", json!({"id": id, "title": "u"}));
    assert_eq!(set["comments"].as_array().unwrap().len(), 1, "{set}");
}

#[test]
fn task_list_commented_counts_a_comment_on_any_document() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);
    add(&mut client, json!({"title": "quiet"}));
    comment_on_design(&mut client, &task["id"]);

    let listed = client.ok("task.list", json!({"commented": true}));

    assert_eq!(ids(&listed), [task["id"].as_str().unwrap()]);
    assert_eq!(listed[0]["comments"][0]["document"], "design");
}

#[test]
fn document_comment_done_clears_a_comment_on_that_document_only() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);
    let id = &task["id"];
    let comment = comment_on_design(&mut client, id)["comments"][0]["id"].clone();

    let on_research = client.error_code("task.comment_done", json!({"id": id, "comment": comment}));
    let elsewhere = client.error_code(
        "document.comment_done",
        json!({"owner": id, "name": "notes", "comment": comment}),
    );
    client.ok("subscribe", json!({}));
    let done = client.ok(
        "document.comment_done",
        json!({"owner": id, "name": "design", "comment": comment}),
    );

    assert_eq!((on_research, elsewhere), (-32001, -32001));
    assert_eq!(done["comments"], json!([]));
    assert_eq!(client.event()["params"]["changed"], json!(["comments"]));
    client.no_event();
}

#[test]
fn document_comment_refuses_a_document_that_does_not_exist() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);

    let code = client.error_code(
        "document.comment",
        json!({"owner": task["id"], "name": "notes", "by": "person", "body": "Why?",
               "start": 5, "end": 5, "snippet": "In the cart.\n"}),
    );

    assert_eq!(code, -32602);
}

#[test]
fn document_comment_on_research_is_stored_as_task_comment_stores_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = researched(&mut client);

    client.ok(
        "document.comment",
        json!({"owner": task["id"], "name": "research", "by": "person", "body": "Which cart?",
               "start": 5, "end": 5, "snippet": "In the cart.\n"}),
    );

    let got = client.ok("task.get", json!({"id": task["id"]}));
    assert_eq!(got["comments"][0]["body"], "Which cart?");
    let stored = std::fs::read_to_string(file(&task)).unwrap();
    assert!(!stored.contains("document:"), "{stored}");
}

#[test]
fn document_deleted_by_hand_is_listed_until_its_comments_are_cleared() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = designed(&mut client);
    let commented = comment_on_design(&mut client, &task["id"]);
    std::fs::remove_file(file(&commented)).unwrap();
    let design = json!({"owner": task["id"], "name": "design"});

    let left = client.ok("document.get", design.clone());
    let listed = client.ok("task.get", json!({"id": task["id"]}));
    let mut clear = design.clone();
    clear["comment"] = left["comments"][0]["id"].clone();
    client.ok("document.comment_done", clear);

    assert_eq!(left["text"], Value::Null);
    assert_eq!(left["comments"][0]["state"], "drifted");
    assert_eq!(
        listed["documents"],
        json!([{"name": "design", "comments": 1}])
    );
    assert_eq!(client.error_code("document.get", design), -32001);
    let cleared = client.ok("task.get", json!({"id": task["id"]}));
    assert_eq!(cleared["documents"], json!([]));
}

/// The document names a Task or Plan lists.
fn names(owner: &Value) -> Vec<&str> {
    owner["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|document| document["name"].as_str().unwrap())
        .collect()
}

#[test]
fn task_list_filters_and_defaults_to_open_and_doing() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::write(vault.join("categories.toml"), CATEGORIES).unwrap();
    });
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let a = add(
        &mut client,
        json!({"title": "a", "category": "review",
                                    "worktree": shop.path}),
    )["id"]
        .clone();
    let b = upsert(&mut client, github("1", json!({"upstream": "open"})))["task"]["id"].clone();
    let c = add(
        &mut client,
        json!({"title": "c", "status": "done", "category": "ci"}),
    )["id"]
        .clone();
    let d = add(&mut client, json!({"title": "d", "category": "ci"}))["id"].clone();
    client.ok("task.claim", json!({"id": d, "by": "me"}));
    let list = |client: &mut Client, filter: Value| {
        let list = client.ok("task.list", filter);
        ids(&list).into_iter().map(String::from).collect::<Vec<_>>()
    };
    let (a, b, c, d) = (
        a.as_str().unwrap(),
        b.as_str().unwrap(),
        c.as_str().unwrap(),
        d.as_str().unwrap(),
    );

    assert_eq!(list(&mut client, json!({})), [a, b, d]);
    assert_eq!(list(&mut client, json!({"status": "done"})), [c]);
    assert_eq!(
        list(&mut client, json!({"status": ["open", "done"]})),
        [a, b, c]
    );
    assert_eq!(list(&mut client, json!({"category": "ci"})), [d]);
    assert_eq!(list(&mut client, json!({"source": "github"})), [b]);
    assert_eq!(list(&mut client, json!({"claimed_by": "me"})), [d]);
    assert_eq!(list(&mut client, json!({"claimed": true})), [d]);
    assert_eq!(list(&mut client, json!({"claimed": false})), [a, b]);
    assert_eq!(list(&mut client, json!({"needs_triage": true})), [b]);
    assert_eq!(list(&mut client, json!({"needs_triage": false})), [a, d]);
    assert_eq!(list(&mut client, json!({"repo": "acme/shop"})), [a]);
    assert_eq!(list(&mut client, json!({"repo": "ACME/Shop"})), [a]);
    assert_eq!(
        list(&mut client, json!({"worktree": shop.path.join(".")})),
        [a]
    );
    assert_eq!(
        list(&mut client, json!({"archived": true})),
        Vec::<String>::new()
    );
    assert_eq!(
        client.error_code("task.list", json!({"status": "nope"})),
        -32602
    );
}

#[test]
fn category_list_names_and_describes_the_categories_in_the_file() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    assert_eq!(client.ok("category.list", json!({})), json!([]));

    std::fs::write(daemon.vault().join("categories.toml"), CATEGORIES).unwrap();

    assert_eq!(
        client.ok("category.list", json!({})),
        json!([{"name": "review", "description": "A review."},
               {"name": "ci", "description": "A build."}])
    );
}

#[test]
fn task_categories_are_reread_when_the_file_changes() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "category": "chores"}));
    assert_eq!(task["needs_triage"], false);

    std::fs::write(daemon.vault().join("categories.toml"), CATEGORIES).unwrap();

    assert_eq!(
        client.ok("task.get", json!({"id": task["id"]}))["needs_triage"],
        true
    );
    assert_eq!(
        client.error_code("task.set", json!({"id": task["id"], "category": "chores"})),
        -32602
    );
    client.ok("task.set", json!({"id": task["id"], "category": "ci"}));

    std::fs::write(daemon.vault().join("categories.toml"), "[[category]\n").unwrap();
    assert_eq!(
        client.error_code("task.get", json!({"id": task["id"]})),
        -32004
    );
}

/// A `repos.toml` naming `acme/shop` at `path`.
fn repos_toml(path: &str) -> String {
    format!("[[repo]]\nname = \"acme/shop\"\npath = \"{path}\"\ndescription = \"The shop.\"\n")
}

#[test]
fn repo_list_gives_each_repos_worktrees_and_marks_a_missing_path() {
    let shop = Repo::new("shop");
    let linked = shop.path.parent().unwrap().join("shop-fix");
    common::git(
        &shop.path,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "fix",
            linked.to_str().unwrap(),
        ],
    );
    let daemon = Daemon::start();
    let mut client = daemon.client();
    assert_eq!(client.ok("repo.list", json!({})), json!([]));
    let text = format!(
        "{}[[repo]]\nname = \"acme/gone\"\npath = \"/nonexistent/gone\"\n",
        repos_toml(&shop.worktree())
    );

    std::fs::write(daemon.vault().join("repos.toml"), text).unwrap();
    let listed = client.ok("repo.list", json!({}));

    assert_eq!(
        listed,
        json!([
            {"name": "acme/shop", "path": shop.worktree(), "description": "The shop.",
             "worktrees": [shop.worktree(), linked.canonicalize().unwrap()],
             "missing": false},
            {"name": "acme/gone", "path": "/nonexistent/gone", "description": null,
             "worktrees": [], "missing": true},
        ])
    );
}

#[test]
fn repo_list_gives_a_path_outside_git_an_error_and_still_lists_the_rest() {
    let shop = Repo::new("shop");
    let plain = tempfile::tempdir().unwrap();
    let plain_path = plain.path().to_str().unwrap();
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let text = format!(
        "[[repo]]\nname = \"acme/plain\"\npath = \"{plain_path}\"\n{}",
        repos_toml(&shop.worktree())
    );

    std::fs::write(daemon.vault().join("repos.toml"), text).unwrap();
    let listed = client.ok("repo.list", json!({}));

    let plain_entry = &listed[0];
    assert_eq!(plain_entry["worktrees"], json!([]));
    assert_eq!(plain_entry["missing"], false);
    let error = plain_entry["error"].as_str().unwrap();
    assert!(error.contains(plain_path), "{error}");
    assert_eq!(listed[1]["worktrees"], json!([shop.worktree()]));
    assert!(listed[1].get("error").is_none(), "{}", listed[1]);
}

#[test]
fn repo_list_rejects_a_bad_repos_toml() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let twice = format!(
        "{}{}",
        repos_toml("/a"),
        repos_toml("/b").replace("acme/shop", "ACME/Shop")
    );
    std::fs::write(daemon.vault().join("repos.toml"), twice).unwrap();

    assert_eq!(client.error_code("repo.list", json!({})), -32004);
    std::fs::write(daemon.vault().join("repos.toml"), repos_toml("relative")).unwrap();
    assert_eq!(client.error_code("repo.list", json!({})), -32004);
}

/// One `[[repo]]` of a `repos.toml`, with what else it has in `more`.
fn listed(name: &str, path: &Path, more: &str) -> String {
    format!("[[repo]]\nname = {name:?}\npath = {path:?}\n{more}\n")
}

/// Writes the vault's `repos.toml` with these entries.
fn list_repos(daemon: &Daemon, entries: &[String]) {
    std::fs::write(daemon.vault().join("repos.toml"), entries.concat()).unwrap();
}

#[test]
fn repo_get_gives_the_listed_name_for_every_name_and_path_of_the_repo() {
    let daemon = Daemon::start();
    let acme = Repo::new("shop");
    let feat = linked(&acme, acme.path.with_file_name("shop-feat"));
    let aliases = "aliases = [\"acme/store\"]";
    list_repos(&daemon, &[listed("shop", &acme.path, aliases)]);
    let mut client = daemon.client();

    for given in [
        json!("Shop"),
        json!("ACME/store"),
        json!("Acme/Shop"),
        json!(acme.path.join("lib")),
        json!(feat),
    ] {
        let got = client.ok("repo.get", json!({"repo": given}));

        assert_eq!(
            got,
            json!({
                "name": "shop",
                "names": ["acme/store", "acme/shop"],
                "listed": true,
                "unread": false,
            }),
            "{given}"
        );
    }
}

#[test]
fn repo_get_of_a_repo_not_listed_gives_the_name_from_its_remote() {
    let daemon = Daemon::start();
    let blog = Repo::new("blog");
    list_repos(&daemon, &[listed("shop", Path::new("/src/shop"), "")]);
    let mut client = daemon.client();

    let by_path = client.ok("repo.get", json!({"repo": blog.path}));
    let by_name = client.ok("repo.get", json!({"repo": "Acme/Till"}));

    assert_eq!(
        by_path,
        json!({"name": "acme/blog", "names": [], "listed": false, "unread": false})
    );
    assert_eq!(
        by_name,
        json!({"name": "Acme/Till", "names": [], "listed": false, "unread": false})
    );
}

#[test]
fn repo_get_names_a_listed_checkout_without_a_remote_and_through_a_symlink() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    common::git(&shop.path, &["remote", "remove", "origin"]);
    let feat = linked(&shop, shop.path.with_file_name("shop-feat"));
    let link = shop.path.with_file_name("link");
    std::os::unix::fs::symlink(&shop.path, &link).unwrap();
    list_repos(&daemon, &[listed("shop", &link, "")]);
    let mut client = daemon.client();

    let main = client.ok("repo.get", json!({"repo": shop.path}));
    let linked = client.ok("repo.get", json!({"repo": feat}));

    assert_eq!(main["name"], "shop");
    assert_eq!(linked["name"], "shop");
}

#[test]
fn repo_get_of_a_path_that_names_no_repo_is_an_error() {
    let daemon = Daemon::start();
    let bare = Repo::new("bare");
    common::git(&bare.path, &["remote", "remove", "origin"]);
    let mut client = daemon.client();

    let unnamed = client.error_code("repo.get", json!({"repo": bare.path}));
    let relative = client.error_code("repo.get", json!({"repo": "./bare"}));

    assert_eq!(unnamed, -32003);
    assert_eq!(relative, -32602);
}

#[test]
fn repo_get_gives_a_remote_two_listed_clones_share_to_the_first_unless_the_other_has_the_alias() {
    let daemon = Daemon::start();
    let one = Repo::new("shop");
    let two = Repo::new("shop");
    let entries = |more| [listed("one", &one.path, ""), listed("two", &two.path, more)];
    let mut client = daemon.client();
    let mut name = |repo: Value| client.ok("repo.get", json!({"repo": repo}))["name"].take();

    list_repos(&daemon, &entries(""));
    let shared = name(json!("acme/shop"));
    let own = [name(json!(one.path)), name(json!(two.path))];
    list_repos(&daemon, &entries("aliases = [\"acme/shop\"]"));
    let aliased = name(json!("acme/shop"));

    assert_eq!(shared, "one");
    assert_eq!(own, ["one", "two"]);
    assert_eq!(aliased, "two");
}

#[test]
fn repo_get_follows_a_changed_remote_and_a_path_that_comes_to_be_there() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let later = shop.path.with_file_name("later");
    list_repos(&daemon, &[listed("shop", &later, "aliases = [\"store\"]")]);
    let mut client = daemon.client();
    let mut name = |repo: &str| client.ok("repo.get", json!({"repo": repo}))["name"].take();

    let missing = [name("store"), name("acme/shop")];
    std::fs::rename(&shop.path, &later).unwrap();
    let there = name("acme/shop");
    let url = "git@example.com:acme/till.git";
    common::git(&later, &["remote", "set-url", "origin", url]);
    let moved = [name("acme/till"), name("acme/shop")];

    assert_eq!(missing, ["shop", "acme/shop"]);
    assert_eq!(there, "shop");
    assert_eq!(moved, ["shop", "acme/shop"]);
}

#[test]
fn repo_get_goes_by_the_last_good_repos_toml_which_is_logged_once_per_change() {
    let mut daemon = Daemon::start();
    let shop = Repo::new("shop");
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);
    let mut client = daemon.client();
    let get = json!({"repo": "acme/shop"});

    let good = client.ok("repo.get", get.clone());
    list_repos(&daemon, &["[[repo]".to_owned()]);
    let bad = client.ok("repo.get", get.clone());
    client.ok("repo.get", get.clone());
    let fails = client.error_code("task.list", json!({"repo": shop.path}));
    list_repos(&daemon, &["[[repo]]".to_owned()]);
    client.ok("repo.get", get.clone());
    let logged = daemon.stderr();
    daemon.start_again();
    let restarted = daemon.client().ok("repo.get", get);

    assert_eq!(good["name"], "shop");
    assert_eq!(bad, good);
    assert_eq!(fails, -32004);
    assert_eq!(logged.matches("bad repos.toml").count(), 2, "{logged}");
    assert_eq!(restarted["name"], "acme/shop");
}

/// The `repo:` line of a task's file.
fn stored_repo(task: &Value) -> String {
    let text = std::fs::read_to_string(file(task)).unwrap();
    let line = text.lines().find(|line| line.starts_with("repo:"));
    line.unwrap().to_owned()
}

#[test]
fn task_of_a_listed_repo_is_stored_under_its_listed_name_however_it_is_given() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let feat = linked(&shop, shop.path.with_file_name("shop-feat"));
    list_repos(
        &daemon,
        &[listed("shop", &shop.path, "aliases = [\"store\"]")],
    );
    let mut client = daemon.client();

    for given in [
        json!({"worktree": feat}),
        json!({"repo": feat}),
        json!({"repo": "store"}),
        json!({"repo": "Acme/Shop"}),
    ] {
        let mut params = json!({"title": "t"});
        params["repo"] = given["repo"].clone();
        params["worktree"] = given["worktree"].clone();
        let task = add(&mut client, params);

        assert_eq!(task["repo"], "shop", "{given}");
        assert_eq!(stored_repo(&task), "repo: shop", "{given}");
    }
}

#[test]
fn task_stored_under_an_old_name_reads_and_matches_as_the_listed_one_from_the_next_request() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let old = add(&mut client, json!({"title": "old", "repo": "Acme/Shop"}));

    list_repos(&daemon, &[listed("shop", &shop.path, "")]);
    let new = add(&mut client, json!({"title": "new", "repo": "shop"}));
    let got = client.ok("task.get", json!({"id": old["id"]}));
    let by_new = client.ok("task.list", json!({"repo": "shop"}));
    let by_old = client.ok("task.list", json!({"repo": "acme/shop"}));

    assert_eq!(got["repo"], "shop");
    assert_eq!(ids(&by_new), [&old["id"], &new["id"]]);
    assert_eq!(by_new[0]["repo"], "shop");
    assert_eq!(by_old, by_new);
    assert_eq!(stored_repo(&old), "repo: Acme/Shop");
}

#[test]
fn task_keeps_its_stored_repo_when_that_is_not_changed() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "repo": "acme/shop"}));
    let id = &task["id"];
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);

    client.ok(
        "task.reply",
        json!({"id": id, "author": "ann", "body": "On it."}),
    );
    client.ok(
        "task.set",
        json!({"id": id, "repo": "shop", "title": "new"}),
    );
    let set = client.ok("task.set", json!({"id": id, "repo": "acme/shop"}));

    assert_eq!(set["title"], "new");
    assert_eq!(set["repo"], "shop");
    assert_eq!(stored_repo(&task), "repo: acme/shop");
}

#[test]
fn task_upsert_reaches_a_repo_listed_under_another_name_and_a_second_changes_nothing() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let item = |id| github(id, json!({"repo": "acme/shop"}));
    let before = upsert(&mut client, item("1"));
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);

    let created = upsert(&mut client, item("2"));
    client.ok("subscribe", json!({}));
    let again = [
        upsert(&mut client, item("1")),
        upsert(&mut client, item("2")),
    ];
    let tasks = client.ok("task.list", json!({"repo": "shop"}));

    assert_eq!(created["task"]["repo"], "shop");
    for again in again {
        assert_eq!(again["created"], false);
        assert_eq!(again["changed"], json!([]));
    }
    assert_eq!(ids(&tasks), [&before["task"]["id"], &created["task"]["id"]]);
    client.no_event();
}

#[test]
fn task_events_name_the_listed_repo_and_its_other_names() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let blocker = add(&mut client, json!({"title": "first", "repo": "acme/till"}));
    let blocked_by = [&blocker["id"]];
    let task = json!({"title": "t", "repo": "acme/shop", "blocked_by": blocked_by});
    let task = add(&mut client, task);
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);
    client.ok("subscribe", json!({}));

    client.ok("task.set", json!({"id": task["id"], "title": "new"}));
    client.ok("task.set", json!({"id": blocker["id"], "status": "done"}));
    let changed = client.event();
    let other = client.event();
    let unblocked = client.event();

    for event in [changed, unblocked] {
        assert_eq!(event["params"]["repo"], "shop", "{event}");
        assert_eq!(
            event["params"]["repo_names"],
            json!(["acme/shop"]),
            "{event}"
        );
    }
    assert_eq!(other["params"]["repo"], "acme/till");
    assert!(other["params"].get("repo_names").is_none(), "{other}");
}

#[test]
fn task_file_written_by_hand_is_announced_under_the_name_repos_toml_gives_by_then() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "repo": "acme/shop"}));
    client.ok("subscribe", json!({}));
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);

    let text = std::fs::read_to_string(file(&task)).unwrap();
    std::fs::write(file(&task), text.replace("title: t", "title: new")).unwrap();
    let event = client.event();

    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["repo"], "shop");
}

#[test]
fn worktree_get_names_the_listed_repo() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let feat = linked(&shop, shop.path.with_file_name("shop-feat"));
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);
    let mut client = daemon.client();

    let got = client.ok("worktree.get", json!({"worktree": feat}));

    assert_eq!(got["repo"], "shop");
}

#[test]
fn repo_get_says_when_a_refused_repos_toml_keeps_it_from_the_listed_names() {
    let mut daemon = Daemon::start();
    let shop = Repo::new("shop");
    let bare = Repo::new("bare");
    common::git(&bare.path, &["remote", "remove", "origin"]);
    let get = json!({"repo": shop.path});

    list_repos(&daemon, &["[[repo]".to_owned()]);
    let after_none = daemon.client().ok("repo.get", get.clone());
    daemon.restart();
    let restarted = daemon.client().ok("repo.get", get.clone());
    let nameless = daemon
        .client()
        .error_code("repo.get", json!({"repo": bare.path}));
    list_repos(&daemon, &[listed("shop", &shop.path, "")]);
    let mended = daemon.client().ok("repo.get", get);

    assert_eq!(after_none["unread"], false);
    assert_eq!(restarted["name"], "acme/shop");
    assert_eq!(restarted["unread"], true);
    assert_eq!(nameless, -32004);
    assert_eq!(mended["name"], "shop");
    assert_eq!(mended["unread"], false);
}

#[test]
fn task_repo_must_be_in_repos_toml_once_it_names_any() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "repo": "acme/other"}));

    std::fs::write(daemon.vault().join("repos.toml"), repos_toml("/src/shop")).unwrap();

    assert_eq!(
        client.error_code("task.add", json!({"title": "t", "repo": "acme/shpo"})),
        -32602
    );
    assert_eq!(
        client.error_code("task.set", json!({"id": task["id"], "repo": "acme/shpo"})),
        -32602
    );
    add(&mut client, json!({"title": "t", "repo": "Acme/Shop"}));
    client.ok("task.set", json!({"id": task["id"], "repo": "acme/shop"}));
    client.ok("task.set", json!({"id": task["id"], "title": "kept repo"}));
}

#[test]
fn task_methods_take_a_checkouts_path_as_a_repo() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let lib = shop.path.join("lib");
    let mut client = daemon.client();

    let added = add(&mut client, json!({"title": "added", "repo": lib}));
    let bare = add(&mut client, json!({"title": "bare"}));
    let set = client.ok("task.set", json!({"id": bare["id"], "repo": shop.path}));
    let upserted = upsert(&mut client, github("1", json!({"repo": shop.path})));
    add(&mut client, json!({"title": "other", "repo": "acme/other"}));
    let listed = client.ok("task.list", json!({"repo": lib}));

    assert_eq!(added["repo"], "acme/shop");
    assert_eq!(set["repo"], "acme/shop");
    assert_eq!(upserted["task"]["repo"], "acme/shop");
    assert_eq!(
        ids(&listed),
        [&added["id"], &bare["id"], &upserted["task"]["id"]]
    );
}

#[test]
fn task_repo_given_as_a_path_is_spelled_and_checked_as_repos_toml_has_it() {
    let shop = Repo::new("shop");
    let blog = Repo::new("blog");
    let toml = repos_toml("/src/shop").replace("acme/shop", "Acme/Shop");
    let daemon = Daemon::start_with(|vault| {
        std::fs::write(vault.join("repos.toml"), toml).unwrap();
    });
    let mut client = daemon.client();

    let task = add(&mut client, json!({"title": "t", "repo": shop.path}));
    let unknown = client.error_code("task.add", json!({"title": "t", "repo": blog.path}));

    assert_eq!(task["repo"], "Acme/Shop");
    assert_eq!(unknown, -32602);
}

#[test]
fn task_repo_path_that_names_no_repo_is_an_error() {
    let daemon = Daemon::start();
    let bare = Repo::new("bare");
    common::git(&bare.path, &["remote", "remove", "origin"]);
    let relative = Repo::new("relative");
    common::git(&relative.path, &["remote", "set-url", "origin", "../shop"]);
    let outside = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "repo": "acme/shop"}));

    for (repo, code) in [
        (json!(bare.path), -32003),
        (json!(relative.path), -32003),
        (json!(outside.path()), -32003),
        (json!(bare.path.join("gone")), -32003),
        (json!("."), -32602),
        (json!(".."), -32602),
        (json!("./shop"), -32602),
        (json!("../shop"), -32602),
    ] {
        let set = client.error_code("task.set", json!({"id": task["id"], "repo": repo}));
        let listed = client.error_code("task.list", json!({"repo": repo}));

        assert_eq!(set, code, "{repo}");
        assert_eq!(listed, code, "{repo}");
    }
    let kept = client.ok("task.get", json!({"id": task["id"]}));
    assert_eq!(kept["repo"], "acme/shop");
}

/// A linked worktree of `repo` at `path`, on a new branch named after its directory.
fn linked(repo: &Repo, path: PathBuf) -> PathBuf {
    let branch = path.file_name().unwrap().to_str().unwrap();
    common::git(
        &repo.path,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            path.to_str().unwrap(),
        ],
    );
    path
}

#[test]
fn worktree_get_finds_the_tasks_and_steps_that_point_at_a_directorys_worktree() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let loose = add(
        &mut client,
        json!({"title": "loose", "worktree": shop.path}),
    );
    let plan = client.ok(
        "plan.add",
        json!({"slug": "cart-fix", "title": "Fix the cart",
               "steps": [{"title": "Code", "worktree": shop.path}, {"title": "Elsewhere"}]}),
    );
    let step = plan["tree"][0]["id"].clone();
    client.ok("task.set", json!({"id": step, "status": "done"}));
    add(
        &mut client,
        json!({"title": "same repo", "repo": "acme/shop"}),
    );

    let found = client.ok("worktree.get", json!({"worktree": shop.path.join("lib")}));

    assert_eq!(found["worktree"], shop.worktree());
    assert_eq!(found["repo"], "acme/shop");
    assert_eq!(ids(&found["tasks"]), [&loose["id"], &step]);
    assert_eq!(found["tasks"][0]["status"], "open");
    assert_eq!(found["tasks"][0]["step_of"], Value::Null);
    assert_eq!(found["tasks"][1]["status"], "done");
    assert_eq!(
        found["tasks"][1]["step_of"],
        json!({"slug": "cart-fix", "title": "Fix the cart", "status": "proposed"})
    );
}

#[test]
fn worktree_get_adds_archived_tasks_only_when_asked() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let plan = client.ok(
        "plan.add",
        json!({"slug": "old", "title": "Old",
               "steps": [{"title": "Code", "worktree": shop.path}]}),
    );
    let step = plan["tree"][0]["id"].clone();
    client.ok("plan.start", json!({"slug": "old"}));
    client.ok("task.set", json!({"id": step, "status": "done"}));
    client.ok("plan.complete", json!({"slug": "old"}));
    client.ok("plan.archive", json!({"slug": "old", "body": "Done.\n"}));
    let live = add(&mut client, json!({"title": "live", "worktree": shop.path}));

    let found = client.ok("worktree.get", json!({"worktree": shop.path}));
    let all = client.ok(
        "worktree.get",
        json!({"worktree": shop.path, "archived": true}),
    );

    assert_eq!(ids(&found["tasks"]), [&live["id"]]);
    assert_eq!(ids(&all["tasks"]), [&step, &live["id"]]);
    assert_eq!(all["tasks"][0]["step_of"]["status"], "archived");
}

#[test]
fn worktree_get_finds_a_deleted_worktrees_archived_tasks_only_when_asked() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let gone = linked(&shop, shop.path.join("trees/fix"));
    let mut client = daemon.client();
    let plan = client.ok(
        "plan.add",
        json!({"slug": "old", "title": "Old",
               "steps": [{"title": "Code", "worktree": gone}]}),
    );
    let step = plan["tree"][0]["id"].clone();
    client.ok("plan.start", json!({"slug": "old"}));
    client.ok("task.set", json!({"id": step, "status": "done"}));
    client.ok("plan.complete", json!({"slug": "old"}));
    client.ok("plan.archive", json!({"slug": "old", "body": "Done.\n"}));
    std::fs::remove_dir_all(&gone).unwrap();

    let unasked = client.error_code("worktree.get", json!({"worktree": gone}));
    let asked = client.ok("worktree.get", json!({"worktree": gone, "archived": true}));

    assert_eq!(unasked, -32003);
    assert_eq!(ids(&asked["tasks"]), [&step]);
}

#[test]
fn worktree_get_tells_a_nested_worktree_from_the_checkout_around_it() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let nested = linked(&shop, shop.path.join("trees/fix"));
    let mut client = daemon.client();
    let outer = add(
        &mut client,
        json!({"title": "outer", "worktree": shop.path}),
    );
    let inner = add(&mut client, json!({"title": "inner", "worktree": nested}));

    let around = client.ok("worktree.get", json!({"worktree": shop.path.join("trees")}));
    let within = client.ok("worktree.get", json!({"worktree": nested.join("lib")}));

    assert_eq!(ids(&around["tasks"]), [&outer["id"]]);
    assert_eq!(ids(&within["tasks"]), [&inner["id"]]);
}

#[test]
fn worktree_get_is_empty_for_a_worktree_nothing_points_at_and_fails_outside_git() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let outside = tempfile::tempdir().unwrap();
    let mut client = daemon.client();

    let found = client.ok("worktree.get", json!({"worktree": shop.path}));
    let loose = client.error_code("worktree.get", json!({"worktree": outside.path()}));
    let gone = client.error_code(
        "worktree.get",
        json!({"worktree": outside.path().join("x")}),
    );
    let relative = client.error_code("worktree.get", json!({"worktree": "shop"}));

    assert_eq!(
        found,
        json!({"worktree": shop.worktree(), "repo": "acme/shop", "tasks": []})
    );
    assert_eq!(loose, -32003);
    assert_eq!(gone, -32003);
    assert_eq!(relative, -32602);
}

#[test]
fn worktree_get_still_finds_the_tasks_of_a_deleted_worktree() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let gone = linked(&shop, shop.path.join("trees/fix"));
    let mut client = daemon.client();
    let task = add(&mut client, json!({"title": "t", "worktree": gone}));
    std::fs::remove_dir_all(&gone).unwrap();

    let found = client.ok("worktree.get", json!({"worktree": gone}));
    let dotted = client.ok(
        "worktree.get",
        json!({"worktree": shop.path.join("lib/../trees/fix")}),
    );

    assert_eq!(found["worktree"], json!(gone));
    assert_eq!(found["repo"], Value::Null);
    assert_eq!(ids(&found["tasks"]), [&task["id"]]);
    assert_eq!(dotted, found);
}

#[test]
fn worktree_get_resolves_a_worktree_written_by_hand() {
    let shop = Repo::new("shop");
    let link = shop.path.parent().unwrap().join("link");
    std::os::unix::fs::symlink(&shop.path, &link).unwrap();
    let id = "01JD2F8K6T3W9Q4N7B5X0C1M2P";
    let text = task_text(id, "open").replace(
        "status: open",
        &format!("status: open\nworktree: {}", link.display()),
    );
    let daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("tasks")).unwrap();
        std::fs::write(vault.join(format!("tasks/{id}.md")), text).unwrap();
    });
    let mut client = daemon.client();

    let found = client.ok("worktree.get", json!({"worktree": shop.path}));

    assert_eq!(ids(&found["tasks"]), [id]);
}

#[test]
fn task_events_announce_adds_and_changes_with_the_fields_that_changed() {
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

    let task = add(
        &mut client,
        json!({"title": "t", "worktree": shop.path, "category": "review"}),
    );
    for subscriber in [&mut in_shop, &mut everywhere] {
        let event = subscriber.event();
        assert_eq!(event["method"], "task.added");
        assert_eq!(event["params"], task);
        subscriber.no_event();
    }

    let mut changed = client.ok("task.claim", json!({"id": task["id"], "by": "me"}));
    for left_out in ["replies", "comments", "needs_triage", "archived"] {
        changed.as_object_mut().unwrap().remove(left_out);
    }
    changed["changed"] = json!(["status", "claimed_by", "claimed_at", "locked"]);
    for subscriber in [&mut in_shop, &mut everywhere] {
        let event = subscriber.event();
        assert_eq!(event["method"], "task.changed");
        assert_eq!(event["params"], changed);
        subscriber.no_event();
    }

    let loose = add(
        &mut client,
        json!({"title": "no worktree", "category": "review"}),
    );
    assert_eq!(everywhere.event()["params"]["id"], loose["id"]);
    everywhere.no_event();
    in_shop.no_event();
    in_blog.no_event();
}

#[test]
fn task_changed_says_whether_the_task_is_blocked_and_what_its_body_is() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let blocker = add(&mut client, json!({"title": "First", "category": "ci"}));
    let task = add(
        &mut client,
        json!({"title": "Second", "body": "Why.\n", "category": "ci",
               "blocked_by": [blocker["id"]]}),
    );
    client.ok("subscribe", json!({}));

    client.ok("task.set", json!({"id": task["id"], "priority": "high"}));
    client.ok(
        "task.research",
        json!({"id": task["id"], "author": "me", "body": "Found."}),
    );

    for changed in ["priority", "research"] {
        let event = client.event();
        assert_eq!(event["params"]["changed"], json!([changed]));
        assert_eq!(event["params"]["blocked"], true);
        assert_eq!(event["params"]["blocked_by"], json!([blocker["id"]]));
        assert_eq!(event["params"]["body"], "Why.\n");
    }
}

#[test]
fn task_needs_triage_follows_the_add_or_change_that_caused_it() {
    let daemon = Daemon::start();
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));
    let mut client = daemon.client();

    let task = upsert(&mut client, github("1", json!({})))["task"].clone();
    assert_eq!(events.event()["method"], "task.added");
    let event = events.event();
    assert_eq!(event["method"], "task.needs_triage");
    let mut added = task.clone();
    added["added"] = json!(true);
    assert_eq!(event["params"], added);
    events.no_event();

    client.ok(
        "task.set",
        json!({"id": task["id"], "category": "ci", "triage": {"by": "claude"}}),
    );
    assert_eq!(events.event()["method"], "task.changed");
    events.no_event();

    client.ok(
        "task.set",
        json!({"id": task["id"], "triage": {"by": "model", "confidence": 0.2}}),
    );
    assert_eq!(events.event()["method"], "task.changed");
    let event = events.event();
    assert_eq!(event["method"], "task.needs_triage");
    assert!(event["params"].get("added").is_none(), "{event}");
    events.no_event();

    add(
        &mut client,
        json!({"title": "done already", "status": "done"}),
    );
    assert_eq!(events.event()["method"], "task.added");
    events.no_event();
}

#[test]
fn task_watcher_announces_hand_edits_and_locks_a_status_changed_by_hand() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = upsert(
        &mut client,
        github("1", json!({"category": "ci", "repo": "ACME/shop"})),
    )["task"]
        .clone();
    client.ok("subscribe", json!({}));

    let text = std::fs::read_to_string(file(&task)).unwrap();
    std::fs::write(file(&task), text.replace("status: open", "status: dropped")).unwrap();

    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["status"], "dropped");
    assert_eq!(event["params"]["changed"], json!(["status", "locked"]));
    client.no_event();
    let reread = client.ok("task.get", json!({"id": task["id"]}));
    assert_eq!(reread["locked"], json!(["status"]));
    assert_eq!(
        upsert(&mut client, github("1", json!({"upstream": "open"})))["task"]["status"],
        "dropped"
    );
    assert_eq!(client.event()["params"]["changed"], json!(["upstream"]));

    std::fs::remove_file(file(&task)).unwrap();
    let event = client.event();
    assert_eq!(event["method"], "task.changed");
    assert_eq!(event["params"]["deleted"], true);
    assert_eq!(event["params"]["repo"], "ACME/shop");
    assert_eq!(event["params"]["title"], task["title"]);
    assert_eq!(event["params"]["changed"], json!([]));
    client.no_event();
    assert_eq!(
        client.error_code("task.get", json!({"id": task["id"]})),
        -32001
    );
}

#[test]
fn task_watcher_announces_a_task_file_created_outside_loomd() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    client.ok("subscribe", json!({}));
    let dir = daemon.vault().join("tasks");

    std::fs::write(dir.join("01HAND.md"), task_text("01HAND", "open")).unwrap();

    let event = client.event();
    assert_eq!(event["method"], "task.added");
    assert_eq!(event["params"]["id"], "01HAND");
    assert_eq!(event["params"]["body"], "Written by hand.\n");
    assert_eq!(client.event()["method"], "task.needs_triage");
    client.no_event();
    assert_eq!(ids(&client.ok("task.list", json!({}))), ["01HAND"]);
}

#[test]
fn task_index_is_rebuilt_from_the_files() {
    let mut daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("tasks")).unwrap();
        std::fs::write(vault.join("tasks/01GOOD.md"), task_text("01GOOD", "open")).unwrap();
        std::fs::write(vault.join("tasks/broken.md"), "no frontmatter\n").unwrap();
    });
    let mut client = daemon.client();
    assert_eq!(ids(&client.ok("task.list", json!({}))), ["01GOOD"]);

    assert_eq!(
        client.ok("index.rebuild", json!({})),
        json!({"indexed": 1, "skipped": 1})
    );
    assert_eq!(ids(&client.ok("task.list", json!({}))), ["01GOOD"]);
    let log = daemon.stderr();
    assert!(log.contains("tasks/broken.md"), "{log}");
}

#[test]
fn task_watcher_locks_a_category_a_person_sets_by_hand() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let task = upsert(&mut client, github("1", json!({})))["task"].clone();
    client.ok("subscribe", json!({}));

    let text = std::fs::read_to_string(file(&task)).unwrap();
    let by_hand = text.replace(
        "category: null\ntriage: null\n",
        "category: ci\ntriage: {by: person}\n",
    );
    assert_ne!(by_hand, text);
    std::fs::write(file(&task), by_hand).unwrap();

    let event = client.event();
    assert_eq!(
        event["params"]["changed"],
        json!(["category", "triage", "locked"])
    );
    client.no_event();
    let after = upsert(&mut client, github("1", json!({"category": "review"})))["task"].clone();
    assert_eq!(after["locked"], json!(["category"]));
    assert_eq!(after["category"], "ci");
}
