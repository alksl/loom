//! What a label set follows, against a real loomd on a temp socket, through the harness in
//! `common`.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use common::*;
use serde_json::{Value, json};

const INVALID_PARAMS: i64 = -32602;
const NOT_A_RECEIVER: i64 = -32017;

/// A connection that holds `labels`, subscribed to every event.
fn holder(daemon: &Daemon, by: &str, labels: &[&str]) -> Client {
    let mut client = daemon.client();
    client.ok("subscribe", json!({}));
    client.ok("labels.take", json!({"labels": labels, "by": by}));
    client
}

/// The files in the vault's `follows/`, sorted.
fn files(daemon: &Daemon) -> Vec<PathBuf> {
    let dir = std::fs::read_dir(daemon.vault().join("follows")).unwrap();
    let mut files: Vec<PathBuf> = dir.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    files
}

#[test]
fn follow_add_and_remove_answer_what_the_set_follows() {
    let daemon = Daemon::start();
    let mut client = holder(&daemon, "one", &["fruit=pear", "colour=green"]);

    let first = client.ok(
        "follow.add",
        json!({"worktrees": ["/src/shop"], "tasks": [{"plan": "cart-fix"}]}),
    );
    let more = client.ok(
        "follow.add",
        json!({"tasks": [{"repo": "Acme/Shop"}, {"category": "ci"}, {"needs_triage": true}]}),
    );
    let less = client.ok(
        "follow.remove",
        json!({"worktrees": ["/src/shop"], "tasks": [{"plan": "cart-fix"}, {"repo": "acme/shop"}]}),
    );

    let labels = json!(["colour=green", "fruit=pear"]);
    assert_eq!(
        first,
        json!({"labels": labels, "worktrees": ["/src/shop"], "tasks": [{"plan": "cart-fix"}]})
    );
    assert_eq!(
        more["tasks"],
        json!([{"needs_triage": true}, {"category": "ci"}, {"plan": "cart-fix"},
               {"repo": "acme/shop"}])
    );
    assert_eq!(
        less,
        json!({"labels": labels, "worktrees": [],
               "tasks": [{"needs_triage": true}, {"category": "ci"}]})
    );
}

#[test]
fn follow_of_a_set_is_kept_through_a_restart_and_a_rebuild_and_so_is_an_unfollow() {
    let mut daemon = Daemon::start();
    let mut client = holder(&daemon, "one", &["colour=green"]);
    let both = json!({"worktrees": ["/src/shop", "/src/till"]});
    client.ok("follow.add", both);
    client.ok("follow.remove", json!({"worktrees": ["/src/till"]}));

    daemon.restart();
    let mut client = holder(&daemon, "two", &["colour=green"]);
    client.ok("index.rebuild", json!({}));
    let kept = client.ok("follow.add", json!({"tasks": [{"plan": "cart-fix"}]}));

    assert_eq!(kept["worktrees"], json!(["/src/shop"]));
}

#[test]
fn follow_belongs_to_the_identical_set_only() {
    let daemon = Daemon::start();
    let mut green = holder(&daemon, "one", &["colour=green"]);
    let mut green_pear = holder(&daemon, "two", &["colour=green", "fruit=pear"]);
    green.ok("follow.add", json!({"worktrees": ["/src/shop"]}));

    let other = green_pear.ok("follow.add", json!({"worktrees": ["/src/till"]}));

    assert_eq!(other["worktrees"], json!(["/src/till"]));
}

#[test]
fn follow_needs_labels_and_something_to_follow() {
    let daemon = Daemon::start();
    let mut without = daemon.client();
    let mut client = holder(&daemon, "one", &["colour=green"]);
    let malformed = [
        json!({}),
        json!({"worktrees": ["shop"]}),
        json!({"tasks": [{"plan": "cart-fix", "repo": "acme/shop"}]}),
        json!({"tasks": [{"needs_triage": false}]}),
        json!({"tasks": [{"revisions": "cart-fix"}]}),
    ];

    let unlabelled = without.error_code("follow.add", json!({"worktrees": ["/src/shop"]}));

    assert_eq!(unlabelled, NOT_A_RECEIVER);
    for params in malformed {
        let code = client.error_code("follow.add", params.clone());
        assert_eq!(code, INVALID_PARAMS, "{params}");
    }
}

#[test]
fn follow_file_that_does_not_parse_is_logged_and_left_alone() {
    let broken = "---\nlabels: [colour]\nworktrees: []\ntasks: []\n---\n";
    let mut daemon = Daemon::start_with(|vault| {
        std::fs::create_dir_all(vault.join("follows")).unwrap();
        std::fs::write(vault.join("follows/broken.md"), broken).unwrap();
    });
    let mut client = holder(&daemon, "one", &["colour=green"]);
    client.ok("follow.add", json!({"worktrees": ["/src/shop"]}));

    let files = files(&daemon);
    let log = daemon.stderr();

    assert_eq!(files.len(), 2, "{files:?}");
    let left = std::fs::read_to_string(daemon.vault().join("follows/broken.md"));
    assert_eq!(left.unwrap(), broken);
    assert!(log.contains("follows/broken.md"), "{log}");
}

/// The params of the next event, which is `follows.changed`.
fn follows_changed(client: &mut Client) -> Value {
    let event = client.event();
    assert_eq!(event["method"], "follows.changed", "{event}");
    event["params"].clone()
}

#[test]
fn follows_are_sent_on_a_take_and_to_every_holder_on_a_change() {
    let daemon = Daemon::start();
    let mut one = holder(&daemon, "one", &["colour=green"]);
    let mut other = holder(&daemon, "other", &["colour=red"]);
    let none = follows_changed(&mut one);
    follows_changed(&mut other);

    let shop = json!({"worktrees": ["/src/shop"], "tasks": [{"plan": "cart-fix"}]});
    one.ok("follow.add", shop);
    let own = follows_changed(&mut one);
    let mut two = holder(&daemon, "two", &["colour=green"]);
    let on_take = follows_changed(&mut two);
    two.ok("follow.remove", json!({"worktrees": ["/src/shop"]}));
    let by_other = follows_changed(&mut one);

    let labels = json!(["colour=green"]);
    let plan = json!([{"plan": "cart-fix"}]);
    assert_eq!(
        none,
        json!({"labels": labels, "worktrees": [], "tasks": []})
    );
    assert_eq!(
        own,
        json!({"labels": labels, "worktrees": ["/src/shop"], "tasks": plan})
    );
    assert_eq!(
        on_take,
        json!({"labels": labels, "worktrees": ["/src/shop"], "tasks": plan})
    );
    assert_eq!(
        by_other,
        json!({"labels": labels, "worktrees": [], "tasks": plan})
    );
    one.no_event();
    other.no_event();
}

#[test]
fn follows_that_do_not_change_are_not_sent() {
    let daemon = Daemon::start();
    let mut client = holder(&daemon, "one", &["colour=green"]);
    follows_changed(&mut client);
    client.ok("follow.add", json!({"worktrees": ["/src/shop"]}));
    follows_changed(&mut client);

    client.ok("follow.add", json!({"worktrees": ["/src/shop"]}));
    client.ok("follow.remove", json!({"worktrees": ["/src/till"]}));

    client.no_event();
}

#[test]
fn follows_end_with_a_release_and_with_a_refused_take() {
    let daemon = Daemon::start();
    let mut client = holder(&daemon, "one", &["colour=green"]);
    let mut other = holder(&daemon, "other", &["colour=red"]);
    follows_changed(&mut client);
    follows_changed(&mut other);
    let nothing = json!({"labels": [], "worktrees": [], "tasks": []});

    client.ok("labels.release", json!({}));
    let released = follows_changed(&mut client);
    client.ok("labels.release", json!({}));
    client.no_event();
    client.ok(
        "labels.take",
        json!({"labels": ["colour=green"], "by": "one"}),
    );
    follows_changed(&mut client);
    let take = json!({"labels": ["colour=red"], "exclusive": true, "by": "one"});
    client.call("labels.take", take).unwrap_err();
    let refused = follows_changed(&mut client);

    assert_eq!(released, nothing);
    assert_eq!(refused, nothing);
    client.no_event();
}

/// What is kept for the one set there is, as its file has it.
fn kept(daemon: &Daemon) -> Vec<Value> {
    let files = files(daemon);
    let file = files
        .iter()
        .find(|file| file.extension().unwrap() == "jsonl");
    let text = file.map_or(String::new(), |file| std::fs::read_to_string(file).unwrap());
    let lines = text.lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The front matter of the one set's file.
fn record(daemon: &Daemon) -> Value {
    let files = files(daemon);
    let file = files.iter().find(|file| file.extension().unwrap() == "md");
    let text = std::fs::read_to_string(file.unwrap()).unwrap();
    let front = text.strip_prefix("---\n").unwrap();
    serde_yaml::from_str(front.split("---\n").next().unwrap()).unwrap()
}

/// Closes `client`, and waits until loomd has freed its labels.
fn leave(daemon: &Daemon, client: Client) {
    client.close();
    wait_for_holders(daemon, 0);
}

/// Waits until `count` connections hold labels, since loomd learns of a closed one on its own.
fn wait_for_holders(daemon: &Daemon, count: usize) {
    let deadline = Instant::now() + WAIT;
    let holders = || daemon.client().ok("labels.list", json!({}));
    while holders().as_array().unwrap().len() != count {
        assert!(Instant::now() < deadline, "{}", holders());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until loomd, whose socket is there before that, has read the vault: only then it answers.
fn wait_until_started(daemon: &Daemon) {
    daemon.client().ok("labels.list", json!({}));
}

fn add_note(client: &mut Client, repo: &Repo) -> Value {
    client.ok(
        "note.add",
        json!({"worktree": repo.worktree(), "anchor": {"type": "file", "path": "lib/cart.rb", "rev": repo.head()}, "body": "Discount is lost.\n"}),
    )
}

#[test]
fn follow_changes_are_kept_only_while_nobody_holds_the_set() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let mut one = holder(&daemon, "one", &["colour=green"]);
    let two = holder(&daemon, "two", &["colour=green"]);
    one.ok("follow.add", json!({"tasks": [{"repo": "acme/shop"}]}));
    let add = |title: &str| json!({"title": title, "repo": "acme/shop"});

    client.ok("task.add", add("Held by two"));
    one.close();
    client.ok("task.add", add("Held by one"));
    leave(&daemon, two);
    let missed = client.ok("task.add", add("Held by none"));
    client.ok(
        "task.add",
        json!({"title": "Elsewhere", "repo": "acme/till"}),
    );
    client.ok(
        "message.send",
        json!({"by": "three", "to": ["colour=green"], "body": "Hello"}),
    );
    let kept = kept(&daemon);
    let record = record(&daemon);

    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0]["meta"]["id"], missed["id"], "{kept:?}");
    let content = kept[0]["content"].as_str().unwrap();
    assert!(content.contains("Held by none"), "{content}");
    assert!(kept[0]["at"].is_string(), "{kept:?}");
    assert!(record["free_since"].is_string(), "{record}");
}

#[test]
fn follow_set_misses_the_notes_of_the_worktrees_its_sessions_ran_in() {
    let daemon = Daemon::start();
    let [shop, till, stock] = ["shop", "till", "stock"].map(Repo::new);
    let mut client = daemon.client();
    let take = |repo: &Repo, by: &str| {
        let mut session = daemon.client();
        session.ok(
            "labels.take",
            json!({"labels": ["colour=green"], "by": by, "dir": repo.worktree()}),
        );
        session
    };

    let first = take(&stock, "one");
    leave(&daemon, first);
    let second = take(&shop, "two");
    let third = take(&till, "three");
    second.close();
    leave(&daemon, third);
    let noted = [&shop, &till].map(|repo| add_note(&mut client, repo));
    add_note(&mut client, &stock);
    let kept = kept(&daemon);

    let ids: Vec<&Value> = kept.iter().map(|change| &change["meta"]["id"]).collect();
    assert_eq!(ids, [&noted[0]["id"], &noted[1]["id"]]);
}

#[test]
fn follow_set_is_free_from_the_start_of_loomd_when_it_was_held_at_its_end() {
    let mut daemon = Daemon::start();
    let _held = holder(&daemon, "one", &["colour=green"]);
    let held = record(&daemon);

    daemon.restart();
    wait_until_started(&daemon);
    let after = record(&daemon);

    assert_eq!(held["free_since"], Value::Null);
    assert!(after["free_since"].is_string(), "{after}");
}

#[test]
fn follow_change_that_cannot_be_kept_fails_nothing() {
    let daemon = Daemon::start();
    let mut client = holder(&daemon, "one", &["colour=green"]);
    client.ok("follow.add", json!({"tasks": [{"repo": "acme/shop"}]}));
    leave(&daemon, client);
    let record = files(&daemon).remove(0);
    std::fs::create_dir(record.with_extension("jsonl")).unwrap();

    let add = json!({"title": "Lost", "repo": "acme/shop"});
    let added = daemon.client().call("task.add", add);

    assert!(added.is_ok(), "{added:?}");
}

/// The params of the next event, which is `follows.missed`.
fn missed(client: &mut Client) -> Value {
    let event = client.event();
    assert_eq!(event["method"], "follows.missed", "{event}");
    event["params"].clone()
}

/// What the set `colour=green` follows, after a session that followed the repo acme/shop has left.
fn left_following(daemon: &Daemon) {
    let mut client = holder(daemon, "one", &["colour=green"]);
    client.ok("follow.add", json!({"tasks": [{"repo": "acme/shop"}]}));
    leave(daemon, client);
}

fn add_task(client: &mut Client, title: &str) -> Value {
    client.ok("task.add", json!({"title": title, "repo": "acme/shop"}))
}

/// A connection that takes `colour=green`, past the event with its follows.
fn back(daemon: &Daemon, by: &str) -> Client {
    let mut client = holder(daemon, by, &["colour=green"]);
    follows_changed(&mut client);
    client
}

#[test]
fn follows_missed_go_to_the_first_session_back_until_they_are_reported_pushed() {
    let mut daemon = Daemon::start();
    left_following(&daemon);
    let [one, two] = ["One", "Two"].map(|title| add_task(&mut daemon.client(), title));

    let mut first = back(&daemon, "first");
    let handed = missed(&mut first);
    let mut second = back(&daemon, "second");
    second.no_event();
    first.close();
    let after_first = missed(&mut second);
    daemon.restart();
    let mut third = back(&daemon, "third");
    let after_restart = missed(&mut third);
    let ids = |params: &Value| -> Vec<Value> {
        let changes = params["changes"].as_array().unwrap().iter();
        changes.map(|change| change["id"].clone()).collect()
    };
    let labels = json!(["colour=green"]);
    let first_id = &ids(&handed)[..1];
    let pushed = json!({"labels": labels, "ids": first_id, "dropped": 0});
    third.ok("follow.pushed", pushed);
    leave(&daemon, third);
    let mut fourth = back(&daemon, "fourth");
    let left = missed(&mut fourth);
    let pushed = json!({"labels": labels, "ids": ids(&left), "dropped": 0});
    daemon.client().ok("follow.pushed", pushed);
    leave(&daemon, fourth);
    let mut fifth = back(&daemon, "fifth");

    assert_eq!(handed["labels"], labels);
    assert_eq!(handed["dropped"], 0);
    let tasks = [0, 1].map(|i| handed["changes"][i]["meta"]["id"].clone());
    assert_eq!(tasks, [one["id"].clone(), two["id"].clone()]);
    assert_eq!(after_first, handed);
    assert_eq!(after_restart, handed);
    assert_eq!(left["changes"], json!([handed["changes"][1]]));
    fifth.no_event();
    assert_eq!(files(&daemon).len(), 1);
}

#[test]
fn follows_missed_come_after_the_messages_that_wait() {
    let daemon = Daemon::start();
    left_following(&daemon);
    add_task(&mut daemon.client(), "One");
    let hello = json!({"by": "two", "to": ["colour=green"], "body": "Hello"});
    daemon.client().ok("message.send", hello);

    let mut client = back(&daemon, "three");
    let first = client.event();

    assert_eq!(first["method"], "message.unread", "{first}");
    missed(&mut client);
    client.no_event();
}

#[test]
fn follows_missed_are_not_given_to_a_refused_session_or_one_that_hears_nothing() {
    let daemon = Daemon::start();
    left_following(&daemon);
    add_task(&mut daemon.client(), "One");
    let take = json!({"labels": ["colour=green"], "exclusive": true, "by": "deaf"});
    let mut deaf = daemon.client();
    deaf.ok("labels.take", take.clone());

    let mut refused = daemon.client();
    refused.ok("subscribe", json!({}));
    refused.call("labels.take", take).unwrap_err();
    refused.no_event();
    leave(&daemon, deaf);
    let mut client = back(&daemon, "two");

    missed(&mut client);
}

/// The file of the set `colour=<colour>`, free since `free_since`, which followed one worktree.
fn free_set(colour: &str, free_since: &str) -> String {
    format!(
        "---\nlabels: [colour={colour}]\nworktrees: [/src/shop]\ntasks: []\ndirs: []\n\
         free_since: {free_since}\n---\n"
    )
}

#[test]
fn follow_set_nobody_held_for_30_days_is_let_go_at_start_with_what_it_missed() {
    let days_ago = |days: u64| {
        let ago = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        humantime::format_rfc3339_seconds(ago).to_string()
    };
    let kept = r#"{"id":"1","at":"2026-12-22T09:00:00Z","content":"One","meta":{}}"#;
    let daemon = Daemon::start_with(|vault| {
        let dir = vault.join("follows");
        std::fs::create_dir_all(&dir).unwrap();
        let sets = [
            ("old", days_ago(31)),
            ("recent", days_ago(29)),
            ("held", "null".to_owned()),
            ("garbled", "long ago".to_owned()),
        ];
        for (name, free_since) in sets {
            std::fs::write(dir.join(format!("{name}.md")), free_set(name, &free_since)).unwrap();
        }
        std::fs::write(dir.join("old.jsonl"), format!("{kept}\n")).unwrap();
    });

    wait_until_started(&daemon);
    let files = files(&daemon);
    let names: Vec<_> = files.iter().map(|file| file.file_name().unwrap()).collect();

    assert_eq!(names, ["garbled.md", "held.md", "recent.md"]);
}

#[test]
fn follow_of_a_plan_ends_for_every_set_when_the_plan_is_archived() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let plan = json!({"slug": "cart-fix", "title": "Fix the cart", "steps": []});
    client.ok("plan.add", plan);
    let follow = json!({"tasks": [{"plan": "cart-fix"}, {"repo": "acme/shop"}]});
    let mut held = holder(&daemon, "one", &["colour=green"]);
    held.ok("follow.add", follow.clone());
    let mut absent = holder(&daemon, "two", &["colour=red"]);
    absent.ok("follow.add", follow);
    absent.close();

    client.ok("plan.start", json!({"slug": "cart-fix"}));
    client.ok("plan.complete", json!({"slug": "cart-fix"}));
    client.ok("plan.archive", json!({"slug": "cart-fix", "body": "Done."}));
    held.ok("labels.list", json!({}));
    held.skip("plan.changed");
    held.skip("plan.added");
    follows_changed(&mut held);
    follows_changed(&mut held);
    let ended = follows_changed(&mut held);

    assert_eq!(ended["tasks"], json!([{"repo": "acme/shop"}]));
    for file in files(&daemon) {
        let text = std::fs::read_to_string(file).unwrap();
        assert!(!text.contains("cart-fix\n"), "{text}");
    }
}

#[test]
fn follow_take_says_until_when_nothing_was_kept_for_the_session() {
    let mut daemon = Daemon::start();
    let take = |daemon: &Daemon, by: &str| {
        let mut client = daemon.client();
        let labels = json!({"labels": ["colour=green"], "by": by});
        let answer = client.ok("labels.take", labels);
        (client, answer["unkept_until"].clone())
    };

    let (one, first) = take(&daemon, "one");
    leave(&daemon, one);
    let (one, back_alone) = take(&daemon, "one");
    let (two, beside_one) = take(&daemon, "two");
    // Its old connection may still be open when the session is back on a new one.
    let (two_again, beside_itself) = take(&daemon, "two");
    two.close();
    two_again.close();
    wait_for_holders(&daemon, 1);
    leave(&daemon, one);
    let freed = record(&daemon)["free_since"].clone();
    let (two, after_one) = take(&daemon, "two");
    leave(&daemon, two);
    daemon.restart();
    let (_one, after_restart) = take(&daemon, "one");

    assert_eq!(first, Value::Null);
    assert_eq!(back_alone, Value::Null);
    assert!(beside_one.is_string(), "{beside_one}");
    assert!(beside_itself.is_string(), "{beside_itself}");
    assert_eq!(after_one, freed);
    assert_eq!(after_restart, Value::Null);
}

#[test]
fn follow_take_beside_only_the_sessions_own_old_connection_misses_nothing() {
    let daemon = Daemon::start();
    let take = json!({"labels": ["colour=green"], "by": "one"});
    let mut old = daemon.client();
    old.ok("labels.take", take.clone());

    let answer = daemon.client().ok("labels.take", take);

    assert_eq!(answer["unkept_until"], Value::Null);
}

#[test]
fn follow_of_a_repo_is_one_whichever_of_its_names_it_is_given_by() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = holder(&daemon, "one", &["colour=green"]);
    client.ok("follow.add", json!({"tasks": [{"repo": "acme/shop"}]}));
    list_as_shop(&daemon, &shop);

    let again = client.ok("follow.add", json!({"tasks": [{"repo": "shop"}]}));
    let removed = client.ok("follow.remove", json!({"tasks": [{"repo": "shop"}]}));
    let old = client.ok("follow.add", json!({"tasks": [{"repo": "Acme/Shop"}]}));
    let by_path = client.ok("follow.add", json!({"tasks": [{"repo": shop.path}]}));
    let gone = client.ok("follow.remove", json!({"tasks": [{"repo": "acme/shop"}]}));

    let shop = json!([{"repo": "shop"}]);
    assert_eq!(again["tasks"], shop);
    assert_eq!(removed["tasks"], json!([]));
    assert_eq!(old["tasks"], shop);
    assert_eq!(by_path["tasks"], shop);
    assert_eq!(gone["tasks"], json!([]));
}

#[test]
fn follow_stored_under_an_old_name_is_told_by_the_listed_one_and_keeps_its_file() {
    let mut daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut client = holder(&daemon, "one", &["colour=green"]);
    client.ok("follow.add", json!({"tasks": [{"repo": "acme/shop"}]}));
    list_as_shop(&daemon, &shop);
    daemon.restart();

    let mut client = holder(&daemon, "two", &["colour=green"]);
    let told = client.event();

    assert_eq!(told["method"], "follows.changed");
    assert_eq!(told["params"]["tasks"], json!([{"repo": "shop"}]));
    let stored = std::fs::read_to_string(&files(&daemon)[0]).unwrap();
    assert!(stored.contains("repo: acme/shop"), "{stored}");
}

#[test]
fn follows_missed_keep_the_changes_of_a_repo_that_was_renamed_since() {
    let daemon = Daemon::start();
    let shop = Repo::new("shop");
    let mut old = holder(&daemon, "one", &["colour=green"]);
    old.ok("follow.add", json!({"tasks": [{"repo": "acme/shop"}]}));
    old.ok("labels.release", json!({}));
    list_as_shop(&daemon, &shop);
    let mut new = holder(&daemon, "two", &["colour=red"]);
    new.ok("follow.add", json!({"tasks": [{"repo": "shop"}]}));
    new.ok("labels.release", json!({}));

    let mut source = daemon.client();
    let item = json!({"source": "github", "external_id": "1", "title": "t", "repo": "acme/shop"});
    let created = source.ok("task.upsert", item);

    for colour in ["colour=green", "colour=red"] {
        let mut back = holder(&daemon, "three", &[colour]);
        back.event();
        let missed = back.event();
        assert_eq!(missed["method"], "follows.missed", "{colour}");
        let change = &missed["params"]["changes"][0];
        assert_eq!(change["meta"]["id"], created["task"]["id"], "{colour}");
        assert_eq!(change["meta"]["repo"], "shop", "{colour}");
    }
}
