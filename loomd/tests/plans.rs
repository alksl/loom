//! `plan.*` against a real loomd on a temp socket and vault: the lifecycle, the tree, the archive
//! move and the events, and the task methods' rules that depend on a plan.

mod common;

use std::path::{Path, PathBuf};

use common::{Client, Daemon, Repo, list_as_shop};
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
fn plan_repos_and_step_repos_must_be_in_repos_toml_once_it_names_any() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::write(
            vault.join("repos.toml"),
            "[[repo]]\nname = \"acme/shop\"\npath = \"/src/shop\"\n",
        )
        .unwrap();
    });
    let mut client = daemon.client();
    add_plan(&mut client, "cart-fix", json!([{"title": "Code"}]));

    for (method, params) in [
        (
            "plan.add",
            json!({"slug": "a", "title": "A", "repos": ["acme/shpo"]}),
        ),
        (
            "plan.add",
            json!({"slug": "b", "title": "B", "steps": [{"title": "s", "repo": "acme/shpo"}]}),
        ),
        (
            "plan.set",
            json!({"slug": "cart-fix", "repos": ["acme/shpo"]}),
        ),
        (
            "plan.expand",
            json!({"slug": "cart-fix", "steps": [{"title": "s", "repo": "acme/shpo"}]}),
        ),
    ] {
        assert_eq!(
            client.error_code(method, params.clone()),
            -32602,
            "{method} {params}"
        );
    }
    assert_eq!(
        client.ok("plan.list", json!({})).as_array().unwrap().len(),
        1
    );
    client.ok(
        "plan.set",
        json!({"slug": "cart-fix", "repos": ["ACME/shop"]}),
    );
}

#[test]
fn plan_methods_take_a_checkouts_path_as_a_repo() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let blog = Repo::new("blog");
    let mut client = daemon.client();

    let added = client.ok(
        "plan.add",
        json!({"slug": "cart-fix", "title": "t", "repos": [shop.path, "acme/api"],
               "steps": [{"title": "Code", "repo": shop.path.join("lib")}]}),
    );
    let expanded = client.ok(
        "plan.expand",
        json!({"slug": "cart-fix", "steps": [{"title": "Post", "repo": blog.path}]}),
    );
    let listed = client.ok("plan.list", json!({"repo": shop.path}));
    let set = client.ok(
        "plan.set",
        json!({"slug": "cart-fix", "repos": [blog.path]}),
    );

    assert_eq!(added["repos"], json!(["acme/shop", "acme/api"]));
    assert_eq!(added["tree"][0]["repo"], "acme/shop");
    assert_eq!(expanded["tree"][1]["repo"], "acme/blog");
    assert_eq!(listed[0]["slug"], "cart-fix");
    assert_eq!(set["repos"], json!(["acme/blog"]));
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

fn append(client: &mut Client, owner: &Value, name: &str, body: &str) -> Value {
    client.ok(
        "document.append",
        json!({"owner": owner, "name": name, "author": "scout", "body": body}),
    )
}

/// A completed plan `slug` whose one step is done, and that step's id.
fn completed_plan(client: &mut Client, slug: &str) -> Value {
    let plan = add_plan(client, slug, json!([{"title": "One"}]));
    let step = plan["tree"][0]["id"].clone();
    client.ok("plan.start", json!({"slug": slug}));
    client.ok("task.set", json!({"id": step, "status": "done"}));
    client.ok("plan.complete", json!({"slug": slug}));
    step
}

#[test]
fn plan_document_is_announced_and_leaves_the_revision_alone() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "shop", json!([]));
    client.ok("subscribe", json!({}));

    let design = append(&mut client, &json!("shop"), "design", "Keep the cart.");
    let designed = client.event();
    let research = append(&mut client, &json!("shop"), "research", "It is slow.");
    let researched = client.event();
    client.no_event();

    let dir = daemon.vault().join("documents/plans/shop");
    assert_eq!(file(&design), dir.join("design.md"));
    assert_eq!(file(&research), dir.join("research.md"));
    assert_eq!(designed["method"], "plan.changed");
    assert_eq!(designed["params"]["slug"], "shop");
    assert_eq!(designed["params"]["changed"], json!(["document:design"]));
    assert_eq!(researched["params"]["changed"], json!(["research"]));
    let got = client.ok("plan.get", json!({"slug": "shop"}));
    assert_eq!(got["revision"], plan["revision"]);
    assert_eq!(
        got["research"],
        json!({"file": research["file"], "text": research["text"]})
    );
    assert_eq!(got["documents"][0]["name"], "design");
    assert_eq!(got["documents"][1]["name"], "research");
    assert!(!got.to_string().contains("Keep the cart."), "{got}");
}

fn comment(client: &mut Client, owner: &Value, name: &str, body: &str) -> Value {
    client.ok(
        "document.comment",
        json!({"owner": owner, "name": name, "by": "person", "body": body, "start": 5, "end": 5,
               "snippet": "Keep the cart.\n"}),
    )
}

#[test]
fn plan_document_comment_is_stored_and_announced_and_leaves_the_revision_alone() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "shop", json!([]));
    append(&mut client, &json!("shop"), "design", "Keep the cart.");
    client.ok("subscribe", json!({}));

    let commented = comment(&mut client, &json!("shop"), "design", "Why keep it?");

    let id = &commented["comments"][0]["id"];
    let changed = client.event();
    assert_eq!(changed["method"], "plan.changed");
    assert_eq!(changed["params"]["changed"], json!(["comments"]));
    assert_eq!(changed["params"]["revision"], plan["revision"]);
    let event = client.event();
    assert_eq!(event["method"], "plan.commented");
    assert_eq!(event["params"]["slug"], "shop");
    assert_eq!(event["params"]["comments"], json!([]));
    assert_eq!(event["params"]["comment"]["id"], *id);
    assert_eq!(event["params"]["comment"]["document"], "design");
    client.no_event();

    let done = client.ok(
        "document.comment_done",
        json!({"owner": "shop", "name": "design", "comment": id}),
    );
    assert_eq!(done["comments"], json!([]));
    let cleared = client.event();
    assert_eq!(cleared["params"]["changed"], json!(["comments"]));
    assert_eq!(cleared["params"]["revision"], plan["revision"]);
    client.no_event();
    assert_eq!(
        client.error_code(
            "document.comment_done",
            json!({"owner": "shop", "name": "design", "comment": id}),
        ),
        -32001
    );
}

#[test]
fn plan_get_returns_only_comments_on_research_and_counts_the_others() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "shop", json!([]));
    for name in ["design", "research"] {
        append(&mut client, &json!("shop"), name, "Keep the cart.");
        comment(&mut client, &json!("shop"), name, name);
    }

    let got = client.ok("plan.get", json!({"slug": "shop"}));
    let set = client.ok("plan.set", json!({"slug": "shop", "title": "t"}));
    let listed = client.ok("plan.list", json!({}));

    for plan in [&got, &set] {
        let comments = plan["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 1, "{plan}");
        assert_eq!(comments[0]["body"], "research");
    }
    assert_eq!(got["comments"][0]["state"], "ok");
    assert_eq!(
        got["documents"],
        json!([{"name": "design", "comments": 1}, {"name": "research", "comments": 1}])
    );
    assert!(listed[0].get("comments").is_none(), "{listed}");
}

#[test]
fn plan_archive_keeps_comments_readable_and_takes_no_more() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    completed_plan(&mut client, "shop");
    append(&mut client, &json!("shop"), "design", "Keep the cart.");
    let commented = comment(&mut client, &json!("shop"), "design", "Why keep it?");
    client.ok("plan.archive", json!({"slug": "shop", "body": "# Shop\n"}));

    let got = client.ok("document.get", json!({"owner": "shop", "name": "design"}));

    assert_eq!(got["comments"], commented["comments"]);
    for (method, params) in [
        (
            "document.comment",
            json!({"by": "person", "body": "b", "start": 5, "end": 5, "snippet": "s"}),
        ),
        (
            "document.comment_done",
            json!({"comment": got["comments"][0]["id"]}),
        ),
    ] {
        let mut params = params;
        params["owner"] = json!("shop");
        params["name"] = json!("design");
        assert_eq!(client.error_code(method, params), -32013, "{method}");
    }
}

#[test]
fn plan_document_saved_by_hand_is_announced() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "shop", json!([]));
    client.ok("subscribe", json!({}));
    let dir = daemon.vault().join("documents/plans/shop");

    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("design.md"), "By hand.\n").unwrap();

    let event = client.event();
    assert_eq!(event["method"], "plan.changed");
    assert_eq!(event["params"]["changed"], json!(["document:design"]));
    client.no_event();
}

#[test]
fn plan_archive_moves_the_documents_of_the_plan_and_its_tasks() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let step = completed_plan(&mut client, "shop");
    let id = step.as_str().unwrap();
    let plan_design = append(&mut client, &json!("shop"), "design", "Keep the cart.");
    append(&mut client, &json!("shop"), "research", "It is slow.");
    let step_design = append(&mut client, &step, "design", "Drop the tax.");
    append(&mut client, &step, "research", "In the cart.");
    client.ok("subscribe", json!({}));

    client.ok("plan.archive", json!({"slug": "shop", "body": "# Shop\n"}));

    let archive = daemon.vault().join("archive");
    for (owner, name, path, body) in [
        (
            json!("shop"),
            "design",
            "documents/plans/shop/design.md".to_owned(),
            "Keep the cart.",
        ),
        (
            json!("shop"),
            "research",
            "documents/plans/shop/research.md".to_owned(),
            "It is slow.",
        ),
        (
            step.clone(),
            "design",
            format!("documents/tasks/{id}/design.md"),
            "Drop the tax.",
        ),
        (
            step.clone(),
            "research",
            format!("research/{id}.md"),
            "In the cart.",
        ),
    ] {
        let got = client.ok("document.get", json!({"owner": owner, "name": name}));
        assert_eq!(file(&got), archive.join(path));
        assert!(got["text"].as_str().unwrap().contains(body), "{got}");
        assert_eq!(got["archived"], true);
        for (method, params) in [
            (
                "document.append",
                json!({"author": "scout", "body": "Late."}),
            ),
            ("document.edit", json!({"old": body, "new": "Late."})),
        ] {
            let mut params = params;
            params["owner"] = owner.clone();
            params["name"] = json!(name);
            assert_eq!(
                client.error_code(method, params),
                -32013,
                "{method} {owner}"
            );
        }
    }
    assert!(!file(&plan_design).parent().unwrap().exists());
    assert!(!file(&step_design).parent().unwrap().exists());
    assert_eq!(client.event()["params"]["archived"], true);
    let (methods, params) = methods_until_plan_changed(&mut client);
    assert!(methods.is_empty(), "{methods:?}");
    assert_eq!(params["archived"], true);
    client.no_event();
}

#[test]
fn plan_archive_retry_moves_the_documents_that_are_left() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let step = completed_plan(&mut client, "shop");
    let id = step.as_str().unwrap();
    let plan_design = append(&mut client, &json!("shop"), "design", "Keep the cart.");
    append(&mut client, &json!("shop"), "notes", "Ask first.");
    let step_design = append(&mut client, &step, "design", "Drop the tax.");
    append(&mut client, &step, "research", "In the cart.");
    let archive = daemon.vault().join("archive");
    for (document, dir) in [
        (&plan_design, "documents/plans/shop".to_owned()),
        (&step_design, format!("documents/tasks/{id}")),
    ] {
        std::fs::create_dir_all(archive.join(&dir)).unwrap();
        std::fs::rename(file(document), archive.join(dir).join("design.md")).unwrap();
    }

    client.ok("plan.archive", json!({"slug": "shop", "body": "# Shop\n"}));

    for (path, body) in [
        (
            "documents/plans/shop/design.md".to_owned(),
            "Keep the cart.",
        ),
        ("documents/plans/shop/notes.md".to_owned(), "Ask first."),
        (format!("documents/tasks/{id}/design.md"), "Drop the tax."),
        (format!("research/{id}.md"), "In the cart."),
    ] {
        let text = std::fs::read_to_string(archive.join(&path)).unwrap();
        assert!(text.contains(body), "{path}: {text}");
    }
}

/// A move stopped by a step's documents leaves the step in `tasks/`, where a retry finds it.
#[test]
fn plan_archive_retry_after_a_step_was_stopped_moves_its_documents() {
    for name in ["design", "research"] {
        let daemon = Daemon::start();
        let mut client = daemon.client();
        let step = completed_plan(&mut client, "shop");
        let id = step.as_str().unwrap();
        append(&mut client, &step, "design", "Drop the tax.");
        append(&mut client, &step, "research", "In the cart.");
        let archive = daemon.vault().join("archive");
        let taken = if name == "research" {
            archive.join(format!("research/{id}.md"))
        } else {
            archive.join(format!("documents/tasks/{id}/design.md"))
        };
        std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
        std::fs::write(&taken, "Old.\n").unwrap();
        let body = json!({"slug": "shop", "body": "# Shop\n"});

        let refused = client.error_code("plan.archive", body.clone());
        let kept = std::fs::read_to_string(&taken).unwrap();
        std::fs::remove_file(&taken).unwrap();
        client.ok("plan.archive", body);

        assert_eq!(refused, -32010, "{name}");
        assert_eq!(kept, "Old.\n", "{name}");
        for (name, body) in [("design", "Drop the tax."), ("research", "In the cart.")] {
            let got = client.ok("document.get", json!({"owner": step, "name": name}));
            assert_eq!(got["archived"], true);
            assert!(got["text"].as_str().unwrap().contains(body), "{got}");
        }
    }
}

#[test]
fn plan_with_a_slug_that_is_no_plain_file_name_has_no_documents() {
    let outside = tempfile::tempdir().unwrap();
    let absolute = outside.path().join("plan").to_str().unwrap().to_owned();
    for slug in ["../../../outside", &absolute, "a/b", ".."] {
        let daemon = Daemon::start_with(|vault| {
            std::fs::create_dir_all(vault.join("plans")).unwrap();
            let text = format!(
                "---\nslug: {slug}\ncreated: 2026-11-15T09:00:00Z\ntitle: t\nstatus: completed\n---\n"
            );
            std::fs::write(vault.join("plans/hand.md"), text).unwrap();
        });
        let mut client = daemon.client();

        for (method, params) in [
            (
                "document.append",
                json!({"owner": slug, "name": "design", "author": "a", "body": "b"}),
            ),
            ("document.get", json!({"owner": slug, "name": "design"})),
            ("plan.get", json!({"slug": slug})),
            ("plan.archive", json!({"slug": slug, "body": "b"})),
        ] {
            assert_eq!(client.error_code(method, params), -32602, "{method} {slug}");
        }

        assert_eq!(client.ok("plan.list", json!({}))[0]["slug"], *slug);
        assert_eq!(entries(outside.path()), 0, "{slug}");
        assert_eq!(entries(&daemon.vault().join("docs")), 0, "{slug}");
        assert_eq!(
            entries(&daemon.vault().join("documents/plans")),
            0,
            "{slug}"
        );
        assert!(!daemon.vault().join("../outside").exists());
    }
}

#[test]
fn plan_expand_refuses_a_slug_that_is_no_plain_file_name_before_it_adds_a_step() {
    let daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("plans")).unwrap();
        std::fs::write(
            vault.join("plans/hand.md"),
            "---\nslug: a/b\ncreated: 2026-11-15T09:00:00Z\ntitle: t\nstatus: in_progress\n---\n",
        )
        .unwrap();
    });
    let mut client = daemon.client();

    let code = client.error_code(
        "plan.expand",
        json!({"slug": "a/b", "steps": [{"title": "Later"}]}),
    );

    assert_eq!(code, -32602);
    assert_eq!(client.ok("task.list", json!({})), json!([]));
}

#[test]
fn plan_archive_refuses_a_step_whose_id_is_no_plain_file_name_before_it_writes() {
    let daemon = Daemon::start_with(|vault| {
        for dir in ["plans", "tasks"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        let front = "created: 2026-11-15T09:00:00Z\ntitle: t";
        for (file, text) in [
            (
                "plans/shop.md",
                format!("slug: shop\n{front}\nstatus: completed"),
            ),
            (
                "tasks/a.md",
                format!("id: a\n{front}\nstatus: done\nplan: shop"),
            ),
            (
                "tasks/b.md",
                format!("id: ../b\n{front}\nstatus: done\nplan: shop"),
            ),
        ] {
            std::fs::write(vault.join(file), format!("---\n{text}\n---\n")).unwrap();
        }
    });
    let mut client = daemon.client();

    let code = client.error_code("plan.archive", json!({"slug": "shop", "body": "b"}));

    assert_eq!(code, -32602);
    assert_eq!(entries(&daemon.vault().join("docs")), 0);
    assert!(daemon.vault().join("tasks/a.md").is_file());
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn plan_archive_never_replaces_a_document_in_the_archive() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    completed_plan(&mut client, "shop");
    let design = append(&mut client, &json!("shop"), "design", "New.");
    let archived = daemon.vault().join("archive/documents/plans/shop");
    std::fs::create_dir_all(&archived).unwrap();
    std::fs::write(archived.join("design.md"), "Old.\n").unwrap();

    let code = client.error_code("plan.archive", json!({"slug": "shop", "body": "# Shop\n"}));

    assert_eq!(code, -32010);
    assert_eq!(
        std::fs::read_to_string(archived.join("design.md")).unwrap(),
        "Old.\n"
    );
    assert!(file(&design).is_file());
    assert_eq!(
        client.ok("plan.get", json!({"slug": "shop"}))["status"],
        "completed"
    );
}

#[test]
fn plan_add_refuses_a_slug_whose_documents_an_earlier_plan_left() {
    for left in ["documents/plans/shop", "archive/documents/plans/shop"] {
        let daemon = Daemon::start();
        let mut client = daemon.client();
        let dir = daemon.vault().join(left);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("design.md"), "The old plan's.\n").unwrap();

        let refused = client.error_code("plan.add", json!({"slug": "shop", "title": "t"}));
        std::fs::remove_file(dir.join("design.md")).unwrap();
        let added = client.ok("plan.add", json!({"slug": "shop", "title": "t"}));

        assert_eq!(refused, -32010, "{left}");
        assert_eq!(added["documents"], json!([]));
    }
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
fn plan_list_matches_a_repo_ignoring_case() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    client.ok(
        "plan.add",
        json!({"slug": "a", "title": "a", "repos": ["ACME/shop"]}),
    );

    let plans = client.ok("plan.list", json!({"repo": "acme/Shop"}));

    assert_eq!(plans[0]["slug"], "a");
    assert_eq!(plans[0]["repos"], json!(["ACME/shop"]));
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
               "completable": false, "changed": [], "new_steps": [], "added": true, "revision": 0})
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
fn plan_step_is_unblocked_once_after_task_changed_when_its_last_blocker_closes() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "deps",
        json!([{"title": "One"}, {"title": "Two"}, {"title": "Three"}]),
    );
    let [one, two, three] = [0, 1, 2].map(|i| plan["tree"][i]["id"].clone());
    client.ok("plan.start", json!({"slug": "deps"}));
    client.ok("task.set", json!({"id": three, "blocked_by": [one, two]}));
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));

    client.ok("task.set", json!({"id": one, "status": "done"}));
    let (after_one, _) = methods_until_plan_changed(&mut events);
    client.ok("task.set", json!({"id": two, "status": "dropped"}));
    let (after_two, _) = methods_until_plan_changed(&mut events);
    client.ok("task.set", json!({"id": one, "title": "One, renamed"}));
    let after_rename = events.event();

    assert_eq!(after_one, ["task.changed"]);
    assert_eq!(after_two, ["task.changed", "task.unblocked"]);
    assert_eq!(after_rename["method"], "task.changed");
    events.no_event();
}

#[test]
fn plan_step_is_unblocked_when_task_set_drops_its_last_open_blocker() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "deps",
        json!([{"title": "One"}, {"title": "Two"}, {"title": "Three"}]),
    );
    let [one, two, three] = [0, 1, 2].map(|i| plan["tree"][i]["id"].clone());
    client.ok("task.set", json!({"id": three, "blocked_by": [one, two]}));
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));

    client.ok("task.set", json!({"id": three, "blocked_by": [one]}));
    let still_blocked = events.event();
    events.no_event();
    client.ok("task.set", json!({"id": three, "blocked_by": []}));
    let changed = events.event();
    let unblocked = events.event();
    client.ok("task.set", json!({"id": three, "blocked_by": [one]}));
    client.ok(
        "task.set",
        json!({"id": three, "status": "dropped", "blocked_by": []}),
    );

    assert_eq!(still_blocked["method"], "task.changed");
    assert_eq!(changed["method"], "task.changed");
    assert_eq!(unblocked["method"], "task.unblocked");
    assert_eq!(unblocked["params"]["id"], three);
    assert_eq!(events.event()["method"], "task.changed");
    assert_eq!(events.event()["method"], "task.changed");
    assert_eq!(events.event()["method"], "plan.changed");
    events.no_event();
}

#[test]
fn plan_unblocked_event_says_which_task_where_it_belongs_and_who_claims_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "deps",
        json!([{"title": "One"}, {"title": "Two"}]),
    );
    let [one, two] = [0, 1].map(|i| plan["tree"][i]["id"].clone());
    client.ok("task.set", json!({"id": two, "blocked_by": [one]}));
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));

    client.ok("task.set", json!({"id": one, "status": "done"}));
    let changed = events.event();
    let unblocked = events.event();

    assert_eq!(changed["method"], "task.changed");
    assert!(humantime::parse_rfc3339(unblocked["at"].as_str().unwrap()).is_ok());
    assert_eq!(
        unblocked,
        json!({"jsonrpc": "2.0", "method": "task.unblocked", "at": unblocked["at"],
               "params": {"id": two, "title": "Two", "claimed_by": null, "plan": "deps",
                          "repo": "acme/shop", "worktree": null}})
    );
}

fn revision(client: &mut Client, slug: &str) -> Value {
    client.ok("plan.get", json!({"slug": slug}))["revision"].clone()
}

#[test]
fn plan_revision_counts_content_changes_but_not_claims_or_progress() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(
        &mut client,
        "rev",
        json!([{"title": "One"}, {"title": "Two"}]),
    );
    let [one, two] = [0, 1].map(|i| plan["tree"][i]["id"].clone());
    let mut seen = vec![revision(&mut client, "rev")];

    client.ok("plan.start", json!({"slug": "rev"}));
    client.ok("task.claim", json!({"id": one, "by": "me"}));
    client.ok("task.release", json!({"id": one}));
    client.ok("task.set", json!({"id": one, "status": "done"}));
    seen.push(revision(&mut client, "rev"));
    client.ok("plan.set", json!({"slug": "rev", "title": "Renamed"}));
    seen.push(revision(&mut client, "rev"));
    client.ok(
        "plan.reply",
        json!({"slug": "rev", "author": "a", "body": "Decided."}),
    );
    seen.push(revision(&mut client, "rev"));
    let expanded = client.ok(
        "plan.expand",
        json!({"slug": "rev", "steps": [{"title": "Three"}]}),
    );
    let three = expanded["tree"][2]["id"].clone();
    seen.push(revision(&mut client, "rev"));
    client.ok("task.set", json!({"id": two, "status": "dropped"}));
    seen.push(revision(&mut client, "rev"));
    let added = client.ok("task.add", json!({"title": "Four", "plan": "rev"}));
    seen.push(revision(&mut client, "rev"));
    client.ok("task.set", json!({"id": added["id"], "parent": three}));
    seen.push(revision(&mut client, "rev"));
    client.ok(
        "task.set",
        json!({"id": added["id"], "plan": null, "parent": null}),
    );
    seen.push(revision(&mut client, "rev"));

    assert_eq!(
        seen,
        json!([0, 0, 1, 2, 3, 4, 5, 6, 7])
            .as_array()
            .unwrap()
            .clone()
    );
}

#[test]
fn plan_revision_rides_on_plan_changed_with_the_writer() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "rev", json!([]));
    assert_eq!(plan["revision"], 0);
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));

    let set = client.ok(
        "plan.set",
        json!({"slug": "rev", "body": "New.\n", "by": "claude-1@/src/a"}),
    );
    let event = events.event();

    assert_eq!(set["revision"], 1);
    assert_eq!(event["method"], "plan.changed");
    assert_eq!(event["params"]["revision"], 1);
    assert_eq!(event["params"]["changed"], json!(["body", "revision"]));
    assert_eq!(event["params"]["by"], "claude-1@/src/a");
    events.no_event();
}

#[test]
fn plan_set_and_expand_with_a_stale_revision_fail_naming_the_current_one() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "rev", json!([]));
    client.ok(
        "plan.set",
        json!({"slug": "rev", "title": "Once", "revision": 0}),
    );

    let set = client
        .call(
            "plan.set",
            json!({"slug": "rev", "title": "Twice", "revision": 0}),
        )
        .unwrap_err();
    let expand = client
        .call(
            "plan.expand",
            json!({"slug": "rev", "revision": 0, "steps": [{"title": "s"}]}),
        )
        .unwrap_err();
    let fresh = client.ok(
        "plan.expand",
        json!({"slug": "rev", "revision": 1, "steps": [{"title": "s"}]}),
    );

    for error in [&set, &expand] {
        assert_eq!(error["code"], -32015, "{error}");
        assert_eq!(error["data"]["revision"], 1, "{error}");
        assert!(
            error["message"].as_str().unwrap().contains("revision 1"),
            "{error}"
        );
    }
    assert_eq!(fresh["title"], "Once");
    assert_eq!(fresh["revision"], 2);
}

#[test]
fn plan_revision_is_bumped_by_a_hand_edit_and_written_back() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = add_plan(&mut client, "hand", json!([]));
    client.ok("subscribe", json!({}));

    let text = std::fs::read_to_string(file(&plan)).unwrap();
    std::fs::write(file(&plan), text.replace("The overview.", "Rewritten.")).unwrap();
    let event = client.event();

    assert_eq!(event["params"]["revision"], 1);
    assert_eq!(event["params"]["changed"], json!(["body", "revision"]));
    let saved = std::fs::read_to_string(file(&plan)).unwrap();
    assert!(saved.contains("revision: 1"), "{saved}");
    assert!(saved.contains("Rewritten."), "{saved}");
    client.no_event();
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
    assert_eq!(event["params"]["changed"], json!(["body", "revision"]));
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

#[test]
fn plan_note_added_names_the_open_and_doing_steps_at_its_worktree() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let steps = json!([{"title": "One", "worktree": shop.path},
                       {"title": "Two", "worktree": shop.path},
                       {"title": "Three", "worktree": shop.path},
                       {"title": "Elsewhere"}]);
    let plan = add_plan(&mut client, "cart-fix", steps);
    let [one, two, three] = [0, 1, 2].map(|i| plan["tree"][i]["id"].clone());
    client.ok("plan.start", json!({"slug": "cart-fix"}));
    client.ok("task.claim", json!({"id": two, "by": "me"}));
    client.ok("task.set", json!({"id": three, "status": "done"}));
    client.ok(
        "task.add",
        json!({"title": "In no plan", "worktree": shop.path}),
    );
    client.ok("subscribe", json!({"cwd": shop.path}));

    let anchor = json!({"type": "range", "path": "lib/tax.rb", "start": 1, "end": 1,
                        "snippet": "TAX = 0.25\n"});
    client.ok(
        "note.add",
        json!({"worktree": shop.path, "anchor": anchor, "body": "Which?\n"}),
    );

    assert_eq!(
        client.event()["params"]["steps"],
        json!([{"id": one, "title": "One", "plan": "cart-fix"},
               {"id": two, "title": "Two", "plan": "cart-fix"}])
    );
}

/// The `new_steps` of the next `plan.changed`.
fn new_steps(events: &mut Client) -> Value {
    methods_until_plan_changed(events).1["new_steps"].clone()
}

#[test]
fn plan_changed_names_the_steps_added_by_whatever_route() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    add_plan(&mut client, "cart-fix", json!([{"title": "One"}]));
    let loose = client.ok("task.add", json!({"title": "Loose"}));
    let mut events = daemon.client();
    events.ok("subscribe", json!({}));

    let steps = json!([{"title": "Two"}, {"title": "Three"}]);
    let expanded = client.ok("plan.expand", json!({"slug": "cart-fix", "steps": steps}));
    let by_expand = new_steps(&mut events);
    let added = client.ok("task.add", json!({"title": "Four", "plan": "cart-fix"}));
    let by_add = new_steps(&mut events);
    client.ok("task.set", json!({"id": loose["id"], "plan": "cart-fix"}));
    let by_set = new_steps(&mut events);
    client.ok("task.set", json!({"id": loose["id"], "status": "dropped"}));
    let by_drop = new_steps(&mut events);

    let tree = &expanded["tree"];
    assert_eq!(
        by_expand,
        json!([{"id": tree[1]["id"], "title": "Two"}, {"id": tree[2]["id"], "title": "Three"}])
    );
    assert_eq!(by_add, json!([{"id": added["id"], "title": "Four"}]));
    assert_eq!(by_set, json!([{"id": loose["id"], "title": "Loose"}]));
    assert_eq!(by_drop, json!([]));
}

#[test]
fn plan_with_one_repo_under_two_names_reads_as_having_it_once() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let both = json!(["acme/shop", "shop"]);
    let old = json!({"slug": "old", "title": "Old", "repos": both});
    let old = client.ok("plan.add", old);
    list_as_shop(&daemon, &shop);

    let steps = json!([{"title": "Code"}]);
    let new = json!({"slug": "new", "title": "New", "repos": both, "steps": steps});
    let new = client.ok("plan.add", new);
    let expanded = client.ok("plan.expand", json!({"slug": "old", "steps": steps}));
    let by_old = client.ok("plan.list", json!({"repo": "acme/shop"}));
    let by_new = client.ok("plan.list", json!({"repo": "shop"}));

    assert_eq!(new["repos"], json!(["shop"]));
    assert_eq!(new["tree"][0]["repo"], "shop");
    assert_eq!(expanded["repos"], json!(["shop"]));
    assert_eq!(expanded["tree"][0]["repo"], "shop");
    assert_eq!(by_new.as_array().unwrap().len(), 2);
    assert_eq!(by_new[0]["repos"], json!(["shop"]));
    assert_eq!(by_old, by_new);
    let stored = |plan: &Value| std::fs::read_to_string(plan["file"].as_str().unwrap()).unwrap();
    assert!(
        stored(&old).contains("- acme/shop\n- shop\n"),
        "{}",
        stored(&old)
    );
    assert!(
        stored(&new).contains("repos:\n- shop\n"),
        "{}",
        stored(&new)
    );
}

#[test]
fn plan_set_with_the_repos_it_reads_as_leaves_the_stored_ones_and_the_revision() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = daemon.client();
    let plan = json!({"slug": "p", "title": "P", "repos": ["acme/shop"]});
    let plan = client.ok("plan.add", plan);
    list_as_shop(&daemon, &shop);

    let same = client.ok("plan.set", json!({"slug": "p", "repos": ["shop"]}));
    let titled = json!({"slug": "p", "repos": ["shop"], "title": "New"});
    let titled = client.ok("plan.set", titled);

    assert_eq!(same["revision"], plan["revision"]);
    assert_eq!(titled["title"], "New");
    assert_eq!(titled["repos"], json!(["shop"]));
    let stored = std::fs::read_to_string(plan["file"].as_str().unwrap()).unwrap();
    assert!(stored.contains("- acme/shop\n"), "{stored}");
}
