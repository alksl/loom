//! `plan.*` against a real loomd on a temp socket and vault: the lifecycle, the tree, the archive
//! move and the events, and the task methods' rules that depend on a plan.

mod common;

use std::path::PathBuf;

use common::{Client, Daemon, Repo};
use serde_json::{Value, json};

fn file(value: &Value) -> PathBuf {
    PathBuf::from(value["file"].as_str().unwrap())
}

fn add_plan(client: &mut Client, slug: &str, steps: Value) -> Value {
    client.ok(
        "plan.add",
        json!({"slug": slug, "title": format!("Plan {slug}"), "body": "The overview.\n",
               "repos": ["acme/shop"], "steps": steps}),
    )
}

/// Drains events until the first `plan.changed`, returning the methods seen on the way.
fn methods_until_plan_changed(client: &mut Client) -> (Vec<String>, Value) {
    let mut methods = Vec::new();
    loop {
        let event = client.event();
        if event["method"] == "plan.changed" {
            return (methods, event["params"].clone());
        }
        methods.push(event["method"].as_str().unwrap().to_owned());
    }
}

#[test]
fn plan_add_writes_the_plan_and_its_steps() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let plan = add_plan(
        &mut client,
        "loom-tasks",
        json!([{"title": "Contract"}, {"title": "File formats", "body": "Detail.\n",
                "category": "review", "priority": "high"}]),
    );

    assert_eq!(file(&plan), daemon.vault().join("plans/loom-tasks.md"));
    assert!(file(&plan).is_file());
    assert_eq!(plan["slug"], "loom-tasks");
    assert_eq!(plan["status"], "proposed");
    assert_eq!(plan["repos"], json!(["acme/shop"]));
    assert_eq!(plan["doc"], Value::Null);
    assert_eq!(plan["replies"], json!([]));
    assert_eq!(plan["body"], "The overview.\n");
    assert_eq!(
        plan["progress"],
        json!({"open": 2, "doing": 0, "done": 0, "dropped": 0})
    );
    assert_eq!(plan["completable"], false);
    let tree = plan["tree"].as_array().unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0]["title"], "Contract");
    assert_eq!(tree[0]["plan"], "loom-tasks");
    assert_eq!(tree[0]["children"], json!([]));
    assert!(tree[0].get("body").is_none() && tree[0].get("replies").is_none());
    assert_eq!(tree[1]["priority"], "high");
    let step = client.ok("task.get", json!({"id": tree[1]["id"]}));
    assert_eq!(step["body"], "Detail.\n");
    assert_eq!(client.ok("plan.get", json!({"slug": "loom-tasks"})), plan);
}

#[test]
fn plan_steps_without_a_repo_get_the_plans_only_repo() {
    let daemon = Daemon::start();
    let blog = Repo::new("blog");
    let mut client = daemon.client();
    let steps = json!([{"title": "Bare"}, {"title": "Own", "repo": "acme/api"},
                       {"title": "Placed", "worktree": blog.path}]);
    let repos = |plan: &Value| -> Vec<Value> {
        let tree = plan["tree"].as_array().unwrap();
        tree.iter().map(|t| t["repo"].clone()).collect()
    };

    let one = add_plan(&mut client, "one", steps.clone());
    assert_eq!(
        repos(&one),
        [json!("acme/shop"), json!("acme/api"), json!("acme/blog")]
    );
    let expanded = client.ok(
        "plan.expand",
        json!({"slug": "one", "parent": one["tree"][0]["id"], "steps": [{"title": "Later"}]}),
    );
    assert_eq!(expanded["tree"][0]["children"][0]["repo"], "acme/shop");

    for (slug, plan_repos) in [
        ("none", json!([])),
        ("two", json!(["acme/shop", "acme/api"])),
    ] {
        let plan = client.ok(
            "plan.add",
            json!({"slug": slug, "title": "t", "repos": plan_repos, "steps": steps}),
        );
        assert_eq!(
            repos(&plan),
            [Value::Null, json!("acme/api"), json!("acme/blog")]
        );
        let expanded = client.ok(
            "plan.expand",
            json!({"slug": slug, "steps": [{"title": "Later"}]}),
        );
        assert_eq!(expanded["tree"][3]["repo"], Value::Null);
    }
}

#[test]
fn plan_add_checks_its_slug_and_doc() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "taken", json!([]));

    for (params, code) in [
        (json!({"slug": "taken", "title": "t"}), -32010),
        (json!({"slug": "Bad_Slug", "title": "t"}), -32602),
        (
            json!({"slug": "ok", "title": "t", "doc": "docs/relative.md"}),
            -32602,
        ),
        (json!({"slug": "ok"}), -32602),
    ] {
        assert_eq!(
            client.error_code("plan.add", params.clone()),
            code,
            "{params}"
        );
    }
    assert_eq!(
        client.error_code("plan.get", json!({"slug": "nope"})),
        -32001
    );
}

#[test]
fn plan_expand_deepens_the_tree_under_a_step() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "deep",
        json!([{"title": "One"}, {"title": "Two"}]),
    );
    let two = plan["tree"][1]["id"].clone();
    let other = add_plan(&mut client, "other", json!([{"title": "Elsewhere"}]));

    let expanded = client.ok(
        "plan.expand",
        json!({"slug": "deep", "parent": two, "steps": [{"title": "Two a"}, {"title": "Two b"}]}),
    );
    let top = client.ok(
        "plan.expand",
        json!({"slug": "deep", "steps": [{"title": "Three"}]}),
    );

    let children = &expanded["tree"][1]["children"];
    assert_eq!(children[0]["title"], "Two a");
    assert_eq!(children[1]["title"], "Two b");
    assert_eq!(children[0]["parent"], two);
    assert_eq!(top["tree"].as_array().unwrap().len(), 3);
    assert_eq!(top["progress"]["open"], 5);
    assert_eq!(
        client.error_code(
            "plan.expand",
            json!({"slug": "deep", "parent": other["tree"][0]["id"], "steps": [{"title": "x"}]})
        ),
        -32602
    );
    // A parent's plan can't move away from its children.
    assert_eq!(
        client.error_code("task.set", json!({"id": two, "plan": "other"})),
        -32602
    );
    // Nor can a parent make a cycle.
    let child = children[0]["id"].clone();
    assert_eq!(
        client.error_code("task.set", json!({"id": two, "parent": child})),
        -32602
    );
}

#[test]
fn plan_set_and_reply_write_the_plan_file() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "set", json!([]));
    let text = std::fs::read_to_string(file(&plan)).unwrap();
    std::fs::write(file(&plan), text.replace("title:", "# kept\ntitle:")).unwrap();

    let set = client.ok(
        "plan.set",
        json!({"slug": "set", "title": "Renamed", "doc": "/src/shop/docs/set.md"}),
    );
    let replied = client.ok(
        "plan.reply",
        json!({"slug": "set", "author": "claude", "body": "Decided."}),
    );
    let cleared = client.ok("plan.set", json!({"slug": "set", "doc": null}));

    assert_eq!(set["title"], "Renamed");
    assert_eq!(set["doc"], "/src/shop/docs/set.md");
    assert_eq!(set["body"], "The overview.\n");
    assert_eq!(replied["replies"][0]["body"], "Decided.");
    assert_eq!(cleared["doc"], Value::Null);
    assert!(
        std::fs::read_to_string(file(&plan))
            .unwrap()
            .contains("# kept\n")
    );
    assert_eq!(
        client.error_code("plan.set", json!({"slug": "set", "doc": "rel.md"})),
        -32602
    );
}

#[test]
fn plan_lifecycle_gates_claims_and_completion() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "life",
        json!([{"title": "One"}, {"title": "Two"}]),
    );
    let (one, two) = (plan["tree"][0]["id"].clone(), plan["tree"][1]["id"].clone());

    assert_eq!(
        client.error_code("task.claim", json!({"id": one, "by": "me"})),
        -32007
    );
    assert_eq!(
        client.error_code("plan.complete", json!({"slug": "life"})),
        -32007
    );
    assert_eq!(
        client.ok("plan.start", json!({"slug": "life"}))["status"],
        "in_progress"
    );
    assert_eq!(
        client.error_code("plan.start", json!({"slug": "life"})),
        -32011
    );
    assert_eq!(
        client.error_code("plan.archive", json!({"slug": "life", "body": "d"})),
        -32008
    );

    client.ok("task.claim", json!({"id": one, "by": "me"}));
    let error = client
        .call("plan.complete", json!({"slug": "life"}))
        .unwrap_err();
    assert_eq!(error["code"], -32009);
    let message = error["message"].as_str().unwrap();
    for id in [&one, &two] {
        assert!(message.contains(id.as_str().unwrap()), "{message}");
    }

    client.ok("task.set", json!({"id": one, "status": "done"}));
    client.ok("task.set", json!({"id": two, "status": "dropped"}));
    let ready = client.ok("plan.get", json!({"slug": "life"}));
    assert_eq!(ready["completable"], true);
    assert_eq!(
        ready["progress"],
        json!({"open": 0, "doing": 0, "done": 1, "dropped": 1})
    );
    let completed = client.ok("plan.complete", json!({"slug": "life"}));
    assert_eq!(
        (&completed["status"], &completed["completable"]),
        (&json!("completed"), &json!(false))
    );
    assert_eq!(
        client.error_code(
            "plan.expand",
            json!({"slug": "life", "steps": [{"title": "x"}]})
        ),
        -32007
    );
}

#[test]
fn plan_archive_writes_the_doc_and_moves_the_plan_and_its_tasks() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "done", json!([{"title": "One"}]));
    let one = plan["tree"][0]["id"].clone();
    let upserted = client.ok(
        "task.upsert",
        json!({"source": "github", "external_id": "1", "title": "From GitHub",
               "repo": "ACME/shop"}),
    );
    let linked = upserted["task"]["id"].clone();
    client.ok("task.set", json!({"id": linked, "plan": "done"}));
    client.ok("plan.start", json!({"slug": "done"}));
    for id in [&one, &linked] {
        client.ok("task.set", json!({"id": id, "status": "done"}));
    }
    client.ok("plan.complete", json!({"slug": "done"}));
    let researched = client.ok(
        "task.research",
        json!({"id": one, "author": "scout", "body": "Found."}),
    )["research"]
        .clone();
    client.ok("subscribe", json!({}));

    let archived = client.ok("plan.archive", json!({"slug": "done", "body": "# Done\n"}));

    let doc = daemon.vault().join("docs/done.md");
    assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# Done\n");
    assert_eq!(archived["status"], "archived");
    assert_eq!(archived["doc"], doc.to_str().unwrap());
    assert_eq!(
        file(&archived),
        daemon.vault().join("archive/plans/done.md")
    );
    assert!(!daemon.vault().join("plans/done.md").exists());
    let task_file = daemon
        .vault()
        .join(format!("archive/tasks/{}.md", one.as_str().unwrap()));
    assert!(task_file.is_file());
    assert_eq!(archived["tree"][0]["archived"], true);

    let moved = [client.event(), client.event()];
    for event in &moved {
        assert_eq!(event["method"], "task.changed");
        assert_eq!(event["params"]["archived"], true);
    }
    let linked_moved = moved.iter().find(|e| e["params"]["id"] == linked).unwrap();
    assert_eq!(linked_moved["params"]["repo"], "ACME/shop");
    let (methods, params) = methods_until_plan_changed(&mut client);
    assert!(methods.is_empty(), "{methods:?}");
    assert_eq!(params["archived"], true);
    assert_eq!(params["status"], "archived");
    assert_eq!(params["changed"], json!(["status", "doc"]));
    client.no_event();

    assert_eq!(client.ok("plan.list", json!({})), json!([]));
    assert_eq!(
        client.ok("plan.list", json!({"status": "archived"}))[0]["slug"],
        "done"
    );
    assert_eq!(client.ok("task.list", json!({"status": "done"})), json!([]));
    let listed = client.ok("task.list", json!({"archived": true}));
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let got = client.ok("task.get", json!({"id": one}));
    assert_eq!(got["file"], task_file.to_str().unwrap());
    let research_file = daemon
        .vault()
        .join(format!("archive/research/{}.md", one.as_str().unwrap()));
    assert_eq!(
        got["research"],
        json!({"file": research_file, "text": researched["text"]})
    );
    assert!(!PathBuf::from(researched["file"].as_str().unwrap()).exists());
    assert_eq!(
        archived["tree"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| &step["research"])
            .collect::<Vec<_>>(),
        [&json!(true), &json!(false)]
    );

    assert_eq!(
        client.error_code("task.set", json!({"id": one, "title": "x"})),
        -32013
    );
    assert_eq!(
        client.error_code("task.reply", json!({"id": one, "author": "a", "body": "b"})),
        -32013
    );
    assert_eq!(
        client.error_code("plan.set", json!({"slug": "done", "title": "x"})),
        -32013
    );
    assert_eq!(
        client.error_code("plan.start", json!({"slug": "done"})),
        -32013
    );
    assert_eq!(
        client.error_code("task.add", json!({"title": "x", "plan": "done"})),
        -32013
    );
    assert_eq!(
        client.error_code("plan.add", json!({"slug": "done", "title": "t"})),
        -32010
    );

    let again = client.ok(
        "task.upsert",
        json!({"source": "github", "external_id": "1", "title": "Changed upstream",
               "upstream": "open"}),
    );
    assert_eq!(again["created"], false);
    assert_eq!(again["changed"], json!([]));
    assert_eq!(again["task"]["title"], "From GitHub");
    assert_eq!(again["task"]["archived"], true);
    client.no_event();
}

#[test]
fn plan_archive_writes_to_the_repo_path_the_plan_names() {
    let daemon = Daemon::start();
    let repo = tempfile::tempdir().unwrap();
    let doc = repo.path().join("docs/tasks.md");
    let mut client = daemon.client();
    client.ok(
        "plan.add",
        json!({"slug": "repo-doc", "title": "t", "doc": doc}),
    );
    client.ok("plan.start", json!({"slug": "repo-doc"}));
    client.ok("plan.complete", json!({"slug": "repo-doc"}));

    let archived = client.ok(
        "plan.archive",
        json!({"slug": "repo-doc", "body": "Doc.\n"}),
    );

    assert_eq!(std::fs::read_to_string(&doc).unwrap(), "Doc.\n");
    assert_eq!(archived["doc"], doc.to_str().unwrap());
    assert!(!daemon.vault().join("docs/repo-doc.md").exists());
}

#[test]
fn plan_list_filters_by_status_and_repo() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "a", json!([]));
    client.ok(
        "plan.add",
        json!({"slug": "b", "title": "b", "repos": ["acme/blog"]}),
    );
    client.ok("plan.start", json!({"slug": "b"}));

    let slugs = |client: &mut Client, filter: Value| -> Vec<String> {
        client
            .ok("plan.list", filter)
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["slug"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(slugs(&mut client, json!({})), ["a", "b"]);
    assert_eq!(slugs(&mut client, json!({"status": "in_progress"})), ["b"]);
    assert_eq!(slugs(&mut client, json!({"repo": "acme/shop"})), ["a"]);
    let entry = &client.ok("plan.list", json!({"repo": "acme/shop"}))[0];
    assert!(entry.get("body").is_none() && entry.get("tree").is_none());
    assert_eq!(entry["progress"]["open"], 0);
}

#[test]
fn plan_events_follow_the_task_events_of_the_same_request() {
    let daemon = Daemon::start();
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));
    let mut in_repo = daemon.client();
    in_repo.ok("subscribe", json!({"cwd": "/"}));
    let mut client = daemon.client();

    let plan = add_plan(
        &mut client,
        "ev",
        json!([{"title": "One", "category": "ci"}]),
    );
    let (methods, params) = methods_until_plan_changed(&mut events);
    assert_eq!(methods, ["task.added"]);
    assert_eq!(
        params,
        json!({"slug": "ev", "file": plan["file"], "status": "proposed",
               "progress": {"open": 1, "doing": 0, "done": 0, "dropped": 0},
               "completable": false, "changed": [], "added": true})
    );
    events.no_event();

    let one = plan["tree"][0]["id"].clone();
    client.ok("task.reply", json!({"id": one, "author": "a", "body": "b"}));
    assert_eq!(events.event()["method"], "task.changed");
    events.no_event();

    client.ok("plan.start", json!({"slug": "ev"}));
    let (methods, params) = methods_until_plan_changed(&mut events);
    assert!(methods.is_empty());
    assert_eq!(params["changed"], json!(["status"]));

    client.ok("task.set", json!({"id": one, "status": "done"}));
    let (methods, params) = methods_until_plan_changed(&mut events);
    assert_eq!(methods, ["task.changed"]);
    assert_eq!(params["changed"], json!(["progress"]));
    assert_eq!(params["completable"], true);
    events.no_event();
    in_repo.no_event();
}

#[test]
fn plan_watcher_announces_hand_edits() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "hand", json!([]));
    client.ok("subscribe", json!({}));

    let text = std::fs::read_to_string(file(&plan)).unwrap();
    std::fs::write(file(&plan), text.replace("The overview.", "Rewritten.")).unwrap();

    let event = client.event();
    assert_eq!(event["method"], "plan.changed");
    assert_eq!(event["params"]["changed"], json!(["body"]));
    client.no_event();

    std::fs::remove_file(file(&plan)).unwrap();
    let event = client.event();
    assert_eq!(event["params"]["deleted"], true);
    client.no_event();
    assert_eq!(
        client.error_code("plan.get", json!({"slug": "hand"})),
        -32001
    );
}

#[test]
fn plan_index_is_rebuilt_from_the_files() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("plans")).unwrap();
        std::fs::write(
            vault.join("plans/hand.md"),
            "---\nslug: hand\ncreated: 2026-11-15T09:00:00Z\ntitle: t\nstatus: proposed\n---\n",
        )
        .unwrap();
    });
    let mut client = daemon.client();

    assert_eq!(client.ok("plan.get", json!({"slug": "hand"}))["title"], "t");
    let rebuilt = client.ok("index.rebuild", json!({}));
    assert_eq!(rebuilt, json!({"indexed": 1, "skipped": 0}));
    assert_eq!(client.ok("plan.list", json!({}))[0]["slug"], "hand");
}

#[test]
fn plan_archive_retry_finishes_a_move_cut_off_after_the_archived_copy_was_written() {
    let plan = |status: &str| {
        format!("---\nslug: half\ncreated: 2026-11-15T09:00:00Z\ntitle: t\nstatus: {status}\n---\n")
    };
    let daemon = Daemon::start_with(|vault| {
        for dir in ["plans", "archive/plans"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        std::fs::write(vault.join("plans/half.md"), plan("completed")).unwrap();
        let doc = vault.join("docs/half.md");
        let archived =
            plan("archived").replace("status:", &format!("doc: {}\nstatus:", doc.display()));
        std::fs::write(vault.join("archive/plans/half.md"), archived).unwrap();
    });
    let mut client = daemon.client();

    let archived = client.ok("plan.archive", json!({"slug": "half", "body": "Again.\n"}));

    assert_eq!(archived["status"], "archived");
    assert_eq!(
        file(&archived),
        daemon.vault().join("archive/plans/half.md")
    );
    assert!(!daemon.vault().join("plans/half.md").exists());
    let doc = std::fs::read_to_string(daemon.vault().join("docs/half.md")).unwrap();
    assert_eq!(doc, "Again.\n");
    assert_eq!(
        client.ok("plan.get", json!({"slug": "half"}))["status"],
        "archived"
    );
}

#[test]
fn plan_archive_leaves_two_different_plans_with_one_slug_alone() {
    let daemon = Daemon::start_with(|vault| {
        for dir in ["docs", "plans", "archive/plans"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        let doc = vault.join("docs/foo.md");
        std::fs::write(&doc, "Old doc.\n").unwrap();
        std::fs::write(
            vault.join("archive/plans/foo.md"),
            format!(
                "---\nslug: foo\ncreated: 2026-01-01T09:00:00Z\ntitle: old\nstatus: archived\n\
                 doc: {}\n---\n",
                doc.display()
            ),
        )
        .unwrap();
        std::fs::write(
            vault.join("plans/foo.md"),
            "---\nslug: foo\ncreated: 2026-11-15T09:00:00Z\ntitle: new\nstatus: completed\n---\n",
        )
        .unwrap();
    });
    let vault = daemon.vault();
    let files = ["archive/plans/foo.md", "plans/foo.md", "docs/foo.md"];
    let before: Vec<_> = files
        .iter()
        .map(|f| std::fs::read_to_string(vault.join(f)).unwrap())
        .collect();
    let mut client = daemon.client();

    assert_eq!(
        client.error_code("plan.archive", json!({"slug": "foo", "body": "New doc.\n"})),
        -32002
    );

    let after: Vec<_> = files
        .iter()
        .map(|f| std::fs::read_to_string(vault.join(f)).unwrap())
        .collect();
    assert_eq!(after, before);
}
