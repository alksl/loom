//! `message.*` against a real loomd on a temp socket, through the harness in `common`.

mod common;

use std::path::{Path, PathBuf};
use std::time::Instant;

use common::*;
use serde_json::{Value, json};

const INVALID_PARAMS: i64 = -32602;
const NOT_FOUND: i64 = -32001;
const DUPLICATE_ID: i64 = -32002;
const NOT_A_RECEIVER: i64 = -32017;

/// A message file from a stated sender to `to`, held, with `more` front matter in place of its
/// defaults.
fn message_file(id: &str, to: &str, more: &str) -> String {
    format!(
        "---\nid: {id}\ncreated: 2026-12-22T09:00:00Z\nfrom: {{ by: ann }}\nto: [{to}]\n{more}---\n\
         Body of {id}.\n"
    )
}

/// Writes a message file into `dir` of the vault, `messages` or `archive/messages`.
fn put(vault: &Path, dir: &str, id: &str, text: &str) -> PathBuf {
    let dir = vault.join(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{id}.md"));
    std::fs::write(&file, text).unwrap();
    file
}

fn ids(messages: &Value) -> Vec<&str> {
    let messages = messages.as_array().unwrap();
    messages.iter().map(|m| m["id"].as_str().unwrap()).collect()
}

/// The ids `message.list` answers with for `params`.
fn listed(client: &mut Client, params: Value) -> Vec<String> {
    let messages = client.ok("message.list", params);
    ids(&messages).into_iter().map(str::to_owned).collect()
}

/// Waits until `met` answers true, for what loomd does on its own.
fn wait_until(what: &str, mut met: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !met() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn message_files_are_listed_without_their_body_and_got_whole() {
    let daemon = Daemon::start_with(|vault| {
        put(vault, "messages", "b", &message_file("b", "fruit=pear", ""));
        put(vault, "messages", "a", &message_file("a", "fruit=pear", ""));
        let old = "archived: 2999-01-01T00:00:00Z\n";
        put(
            vault,
            "archive/messages",
            "c",
            &message_file("c", "fruit=pear", old),
        );
    });
    let mut client = daemon.client();

    let live = client.ok("message.list", json!({}));
    let one = client.ok("message.get", json!({"id": "a"}));
    let archived = client.ok("message.get", json!({"id": "c"}));

    assert_eq!(ids(&live), ["a", "b"]);
    assert!(live[0].get("body").is_none(), "{live}");
    let expected = json!({
        "id": "a", "file": daemon.vault().join("messages/a.md"),
        "created": "2026-12-22T09:00:00Z",
        "from": {"by": "ann", "labels": [], "stated": true}, "to": ["fruit=pear"], "refs": [],
        "reply_to": null, "expects_answer": false, "answered": null, "receivers": [],
        "archived": null, "body": "Body of a.\n",
    });
    assert_eq!(one, expected);
    assert_eq!(archived["archived"], "2999-01-01T00:00:00Z");
}

#[test]
fn message_get_fails_on_an_unknown_id_and_on_one_in_two_files() {
    let daemon = Daemon::start_with(|vault| {
        put(vault, "messages", "a", &message_file("a", "fruit=pear", ""));
        put(vault, "messages", "b", &message_file("a", "fruit=pear", ""));
    });
    let mut client = daemon.client();

    let unknown = client.error_code("message.get", json!({"id": "x"}));
    let twice = client.error_code("message.get", json!({"id": "a"}));

    assert_eq!(unknown, NOT_FOUND);
    assert_eq!(twice, DUPLICATE_ID);
}

#[test]
fn message_list_held_leaves_out_what_has_receivers() {
    let reached = "receivers: [{ labels: [fruit=pear] }]\n";
    let daemon = Daemon::start_with(|vault| {
        put(vault, "messages", "a", &message_file("a", "fruit=pear", ""));
        put(
            vault,
            "messages",
            "b",
            &message_file("b", "fruit=pear", reached),
        );
    });
    let mut client = daemon.client();

    let held = listed(&mut client, json!({"held": true}));

    assert_eq!(held, ["a"]);
}

#[test]
fn message_files_saved_and_deleted_by_hand_are_picked_up() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let file = put(
        &daemon.vault(),
        "messages",
        "a",
        &message_file("a", "fruit=pear", ""),
    );
    wait_until("listed", || listed(&mut client, json!({})) == ["a"]);
    std::fs::write(&file, message_file("a", "fruit=plum", "")).unwrap();
    wait_until("edited", || {
        client.ok("message.list", json!({}))[0]["to"] == json!(["fruit=plum"])
    });
    std::fs::remove_file(&file).unwrap();
    wait_until("gone", || listed(&mut client, json!({})).is_empty());

    assert_eq!(
        client.error_code("message.get", json!({"id": "a"})),
        NOT_FOUND
    );
}

#[test]
fn message_file_that_is_malformed_is_logged_and_left_alone() {
    let everyone = message_file("a", "", "");
    let mut daemon = Daemon::start_with(|vault| {
        put(vault, "messages", "a", &message_file("a", "", ""));
    });
    let mut client = daemon.client();
    let written = put(&daemon.vault(), "messages", "b", "no front matter\n");
    let last = message_file("c", "fruit=pear", "");
    put(&daemon.vault(), "messages", "c", &last);
    wait_until("the good one", || listed(&mut client, json!({})) == ["c"]);

    let log = daemon.stderr();

    let left = std::fs::read_to_string(daemon.vault().join("messages/a.md")).unwrap();
    assert_eq!(left, everyone);
    assert!(written.exists());
    assert!(
        log.contains("messages/a.md: a message names at least one label"),
        "{log}"
    );
    assert!(log.contains("messages/b.md: no frontmatter"), "{log}");
}

/// A connection named `by`, as a session's is: subscribed to every event, and holding `labels`
/// unless there are none.
fn session(daemon: &Daemon, by: &str, labels: &[&str]) -> Client {
    let mut client = daemon.client();
    client.ok("subscribe", json!({}));
    if !labels.is_empty() {
        take(&mut client, by, labels);
    }
    client
}

fn take(client: &mut Client, by: &str, labels: &[&str]) {
    client.ok("labels.take", json!({"labels": labels, "by": by}));
    client.skip("follows.changed");
}

fn send(client: &mut Client, by: &str, to: &[&str], body: &str) -> Value {
    client.ok("message.send", json!({"by": by, "to": to, "body": body}))
}

/// The label sets a message reached.
fn receivers(message: &Value) -> Vec<Value> {
    let receivers = message["receivers"].as_array().unwrap();
    receivers.iter().map(|r| r["labels"].clone()).collect()
}

/// The next event, which has to be a message for this connection: its body and its receiver.
fn received(client: &mut Client) -> (String, Value) {
    let event = client.event();
    assert_eq!(event["method"], "message.unread", "{event}");
    let params = &event["params"];
    let body = params["body"].as_str().unwrap().to_owned();
    (body, params["receiver"].clone())
}

#[test]
fn message_reaches_every_set_with_all_the_labels_and_the_result_names_them() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["colour=green"]);
    let mut red = session(&daemon, "red", &["fruit=pear", "colour=red"]);
    let mut blue = session(&daemon, "blue", &["fruit=pear", "colour=blue"]);
    let mut twin = session(&daemon, "twin", &["colour=blue", "fruit=pear"]);
    let mut plum = session(&daemon, "plum", &["fruit=plum"]);

    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");

    let (red_set, blue_set) = (
        json!(["colour=red", "fruit=pear"]),
        json!(["colour=blue", "fruit=pear"]),
    );
    assert_eq!(sent["outcome"], "sent");
    assert_eq!(receivers(&sent), [red_set.clone(), blue_set.clone()]);
    assert!(sent.get("body").is_none(), "{sent}");
    let from = json!({"by": "one", "labels": ["colour=green"], "stated": false});
    assert_eq!(sent["from"], from);
    assert_eq!(received(&mut red), ("Ripe?".to_owned(), red_set));
    assert_eq!(received(&mut blue), ("Ripe?".to_owned(), blue_set.clone()));
    assert_eq!(received(&mut twin), ("Ripe?".to_owned(), blue_set));
    for client in [&mut one, &mut red, &mut blue, &mut twin, &mut plum] {
        client.no_event();
    }
}

#[test]
fn message_events_reach_no_subscriber_without_the_labels() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut everywhere = session(&daemon, "", &[]);
    let mut in_shop = daemon.client();
    in_shop.ok("subscribe", json!({"cwd": repo.worktree()}));
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);

    send(&mut everywhere, "one", &["fruit=pear"], "Ripe?");

    received(&mut pear);
    everywhere.no_event();
    in_shop.no_event();
}

#[test]
fn message_nobody_matches_is_held_for_the_first_set_that_does() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let held = listed(&mut one, json!({"held": true}));

    let mut plum = session(&daemon, "plum", &["fruit=plum"]);
    let mut red = session(&daemon, "red", &["fruit=pear", "colour=red"]);
    let mut blue = session(&daemon, "blue", &["fruit=pear", "colour=blue"]);

    assert_eq!(sent["outcome"], "held");
    assert_eq!(sent["receivers"], json!([]));
    assert_eq!(held, [sent["id"].as_str().unwrap()]);
    let red_set = json!(["colour=red", "fruit=pear"]);
    assert_eq!(received(&mut red), ("Ripe?".to_owned(), red_set.clone()));
    plum.no_event();
    blue.no_event();
    let message = one.ok("message.get", json!({"id": sent["id"]}));
    assert_eq!(receivers(&message), [red_set]);
}

#[test]
fn message_unread_is_sent_on_every_take_of_its_set_oldest_first() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    for body in ["First", "Second", "Third"] {
        send(&mut one, "one", &["fruit=pear"], body);
        received(&mut pear);
    }
    pear.close();

    let mut next = session(&daemon, "next", &["fruit=pear"]);

    for body in ["First", "Second", "Third"] {
        assert_eq!(received(&mut next).0, body);
    }
    next.no_event();
}

#[test]
fn message_to_the_senders_own_set_reaches_the_others_and_never_the_sender() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["fruit=pear"]);
    let mut two = session(&daemon, "two", &["fruit=pear"]);

    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    take(&mut one, "one", &["fruit=pear"]);
    let mut again = session(&daemon, "one", &["fruit=pear"]);

    assert_eq!(receivers(&sent), [json!(["fruit=pear"])]);
    received(&mut two);
    one.no_event();
    again.no_event();
}

#[test]
fn message_held_is_not_given_to_its_own_sender_but_to_another_with_that_set() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["fruit=pear"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");

    take(&mut one, "one", &["fruit=pear"]);
    let after_own_take = one.ok("message.get", json!({"id": sent["id"]}));
    let mut two = session(&daemon, "two", &["fruit=pear"]);

    assert_eq!(sent["outcome"], "held");
    assert_eq!(after_own_take["receivers"], json!([]));
    received(&mut two);
    one.no_event();
}

#[test]
fn message_from_a_connection_without_labels_records_none_and_a_stated_sender_as_stated() {
    let daemon = Daemon::start();
    let mut none = session(&daemon, "none", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);

    let known = send(&mut none, "none", &["fruit=pear"], "Ripe?");
    let params = json!({"by": "pear", "stated": true, "to": ["fruit=pear"], "body": "Hi"});
    let stated = pear.ok("message.send", params);

    let expected = json!({"by": "none", "labels": [], "stated": false});
    assert_eq!(known["from"], expected);
    let expected = json!({"by": "pear", "labels": [], "stated": true});
    assert_eq!(stated["from"], expected);
    assert_eq!(received(&mut pear).0, "Ripe?");
    assert_eq!(received(&mut pear).0, "Hi");
}

#[test]
fn message_send_refuses_an_empty_address_a_blank_body_and_a_bad_sender() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let refused = [
        json!({"by": "one", "to": [], "body": "Hi"}),
        json!({"by": "one", "to": ["fruit"], "body": "Hi"}),
        json!({"by": "one", "to": ["fruit=pear"], "body": " \n"}),
        json!({"by": " ", "to": ["fruit=pear"], "body": "Hi"}),
        json!({"to": ["fruit=pear"], "body": "Hi"}),
    ];

    for params in refused {
        let code = one.error_code("message.send", params.clone());
        assert_eq!(code, INVALID_PARAMS, "{params}");
    }

    assert!(listed(&mut one, json!({})).is_empty());
    pear.no_event();
}

#[test]
fn message_references_must_exist_when_sent_and_may_go_later() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let mut one = session(&daemon, "", &[]);
    let anchor = json!({"type": "range", "path": "lib/cart.rb", "start": 1, "end": 1,
                        "snippet": "class Cart\n"});
    let task = one.ok("task.add", json!({"title": "Tax"}));
    let plan = one.ok("plan.add", json!({"slug": "tax", "title": "Tax"}));
    let note = json!({"worktree": repo.worktree(), "anchor": anchor, "body": "Hm"});
    let note = one.ok("note.add", note);
    let message = send(&mut one, "one", &["fruit=pear"], "First");
    let with = |refs: Value| json!({"by": "one", "to": ["fruit=pear"], "body": "Hi", "refs": refs});
    let refs = json!([
        {"type": "task", "id": task["id"]},
        {"type": "plan", "slug": plan["slug"]},
        {"type": "note", "id": note["id"]},
        {"type": "message", "id": message["id"]},
        {"type": "path", "path": "/no/such/file"},
    ]);

    let sent = one.ok("message.send", with(refs.clone()));
    std::fs::remove_file(note["file"].as_str().unwrap()).unwrap();
    let missing = [
        json!({"type": "task", "id": "x"}),
        json!({"type": "plan", "slug": "x"}),
        json!({"type": "note", "id": "x"}),
        json!({"type": "message", "id": "x"}),
    ];
    for reference in missing {
        let code = one.error_code("message.send", with(json!([reference])));
        assert_eq!(code, NOT_FOUND, "{reference}");
    }
    let relative = with(json!([{"type": "path", "path": "lib/cart.rb"}]));

    assert_eq!(one.error_code("message.send", relative), INVALID_PARAMS);
    assert_eq!(sent["refs"], refs);
    let kept = one.ok("message.get", json!({"id": sent["id"]}));
    assert_eq!(kept["refs"], refs);
}

#[test]
fn message_list_unread_is_what_waits_for_the_connections_own_set() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let mut twin = session(&daemon, "twin", &["fruit=pear"]);
    let _plum = session(&daemon, "plum", &["fruit=plum"]);
    let to_pear = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    send(&mut one, "one", &["fruit=plum"], "Ripe?");
    send(&mut twin, "twin", &["fruit=pear"], "Mine");

    let unread = listed(&mut twin, json!({"unread": true}));
    let unread_by_pear = listed(&mut pear, json!({"unread": true}));
    let without_labels = one.error_code("message.list", json!({"unread": true}));
    let both = twin.error_code("message.list", json!({"unread": true, "held": true}));

    assert_eq!(unread, [to_pear["id"].as_str().unwrap()]);
    assert_eq!(unread_by_pear.len(), 2);
    assert_eq!(without_labels, NOT_A_RECEIVER);
    assert_eq!(both, INVALID_PARAMS);
}

#[test]
fn message_file_written_by_hand_is_sent_and_a_changed_body_is_not_sent_again() {
    let daemon = Daemon::start();
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let to_pear = message_file("a", "fruit=pear", "");

    let file = put(&daemon.vault(), "messages", "a", &to_pear);
    let first = received(&mut pear);
    let written = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, written.replace("Body of a.", "Changed.")).unwrap();
    pear.no_event();

    assert_eq!(first, ("Body of a.\n".to_owned(), json!(["fruit=pear"])));
    let message = pear.ok("message.get", json!({"id": "a"}));
    assert_eq!(receivers(&message), [json!(["fruit=pear"])]);
    assert_eq!(message["body"], "Changed.\n");
}

#[test]
fn message_held_whose_address_is_changed_by_hand_goes_to_who_matches_now() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let sent = send(&mut one, "one", &["fruit=plum"], "Ripe?");
    let file = daemon
        .vault()
        .join(format!("messages/{}.md", sent["id"].as_str().unwrap()));

    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("fruit=plum", "fruit=pear")).unwrap();

    assert_eq!(received(&mut pear).0, "Ripe?");
}

#[test]
fn message_held_goes_by_the_address_just_corrected_when_the_old_one_is_taken() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut plum = session(&daemon, "plum", &["fruit=plum"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let file = sent["file"].as_str().unwrap();
    let text = std::fs::read_to_string(file).unwrap();

    std::fs::write(file, text.replace("fruit=pear", "fruit=plum")).unwrap();
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);

    assert_eq!(received(&mut plum).0, "Ripe?");
    pear.no_event();
    let message = one.ok("message.get", json!({"id": sent["id"]}));
    assert_eq!(receivers(&message), [json!(["fruit=plum"])]);
}

#[test]
fn message_held_whose_address_was_just_emptied_is_left_as_it_is() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let file = sent["file"].as_str().unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    let to = text
        .lines()
        .position(|line| line.starts_with("to:"))
        .unwrap();
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|line| *line != "- fruit=pear")
        .collect();
    lines[to] = "to: []";
    let nobody = lines.join("\n") + "\n";

    std::fs::write(file, &nobody).unwrap();
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);

    pear.no_event();
    assert_eq!(std::fs::read_to_string(file).unwrap(), nobody);
}

#[test]
fn message_that_cannot_be_written_does_not_fail_the_take_that_would_get_it() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let dir = daemon.vault().join("messages");
    let writable = std::fs::metadata(&dir).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&dir, read_only).unwrap();

    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    pear.no_event();
    std::fs::set_permissions(&dir, writable).unwrap();
    take(&mut pear, "pear", &["fruit=pear"]);

    assert_eq!(received(&mut pear).0, "Ripe?");
}

fn read(client: &mut Client, message: &Value) -> Result<Value, Value> {
    client.call("message.read", json!({"ids": [message["id"]]}))
}

fn get(client: &mut Client, message: &Value) -> Value {
    client.ok("message.get", json!({"id": message["id"]}))
}

/// Where a message is kept: `messages` or `archive/messages`, which must be the only one.
fn kept_in(daemon: &Daemon, message: &Value) -> &'static str {
    let name = format!("{}.md", message["id"].as_str().unwrap());
    let is_in = |dir: &str| daemon.vault().join(dir).join(&name).exists();
    match (is_in("messages"), is_in("archive/messages")) {
        (true, false) => "messages",
        (false, true) => "archive/messages",
        places => panic!("{name} live and archived: {places:?}"),
    }
}

#[test]
fn message_each_receiver_marks_its_own_copy_read_and_the_last_one_archives_it() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut red = session(&daemon, "red", &["fruit=pear", "colour=red"]);
    let mut blue = session(&daemon, "blue", &["fruit=pear", "colour=blue"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");

    read(&mut red, &sent).unwrap();
    let half = get(&mut one, &sent);
    let half_in = kept_in(&daemon, &sent);
    let unread_by_red = listed(&mut red, json!({"unread": true}));
    let unread_by_blue = listed(&mut blue, json!({"unread": true}));
    let answer = read(&mut blue, &sent).unwrap();
    let whole = get(&mut one, &sent);

    assert!(half["receivers"][0]["read"].is_string(), "{half}");
    assert_eq!(half["receivers"][1]["read"], Value::Null);
    assert_eq!(half["archived"], Value::Null);
    assert_eq!(half_in, "messages");
    assert!(unread_by_red.is_empty(), "{unread_by_red:?}");
    assert_eq!(unread_by_blue, [sent["id"].as_str().unwrap()]);
    assert!(whole["archived"].is_string(), "{whole}");
    assert_eq!(kept_in(&daemon, &sent), "archive/messages");
    assert_eq!(answer[0]["archived"], whole["archived"]);
    assert_eq!(answer[0]["file"], whole["file"]);
    assert_eq!(whole["body"], "Ripe?");
}

#[test]
fn message_read_by_one_session_is_read_for_all_that_share_its_set() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let mut twin = session(&daemon, "twin", &["fruit=pear"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    received(&mut twin);

    read(&mut pear, &sent).unwrap();
    let after_first = get(&mut one, &sent);
    let second = read(&mut twin, &sent);
    take(&mut twin, "twin", &["fruit=pear"]);

    assert!(second.is_ok(), "{second:?}");
    assert_eq!(get(&mut one, &sent), after_first);
    twin.no_event();
}

#[test]
fn message_read_takes_an_id_given_twice_once() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let a = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let b = send(&mut one, "one", &["fruit=pear"], "Sweet?");
    let twice = json!({"ids": [a["id"], a["id"], b["id"]]});

    let answer = pear.ok("message.read", twice);

    assert_eq!(ids(&answer), [&a["id"], &b["id"]]);
    assert!(listed(&mut pear, json!({"unread": true})).is_empty());
}

#[test]
fn message_read_is_refused_to_who_did_not_receive_it_and_marks_none_of_the_ids() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["fruit=pear"]);
    let mut none = session(&daemon, "none", &[]);
    let mut more = session(&daemon, "more", &["fruit=plum", "colour=red"]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let to_pear = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let to_more = send(&mut one, "one", &["fruit=plum"], "Ripe?");
    let both = json!({"ids": [to_pear["id"], to_more["id"]]});
    let unknown = json!({"ids": [to_pear["id"], "x"]});

    let by_its_sender = read(&mut one, &to_pear).unwrap_err();
    let without_labels = read(&mut none, &to_pear).unwrap_err();
    let by_another = read(&mut more, &to_pear).unwrap_err();
    let one_of_two = pear.error_code("message.read", both);
    let not_found = pear.error_code("message.read", unknown);

    for error in [by_its_sender, without_labels, by_another] {
        assert_eq!(error["code"], NOT_A_RECEIVER, "{error}");
    }
    assert_eq!(one_of_two, NOT_A_RECEIVER);
    assert_eq!(not_found, NOT_FOUND);
    assert_eq!(listed(&mut pear, json!({"unread": true})).len(), 1);
    assert_eq!(listed(&mut more, json!({"unread": true})).len(), 1);
}

#[test]
fn message_got_by_its_receiver_is_still_unread() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");

    get(&mut pear, &sent);

    assert_eq!(listed(&mut pear, json!({"unread": true})).len(), 1);
    assert_eq!(kept_in(&daemon, &sent), "messages");
}

#[test]
fn message_unread_and_held_ones_survive_a_restart() {
    let mut daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let _pear = session(&daemon, "pear", &["fruit=pear"]);
    send(&mut one, "one", &["fruit=pear"], "Ripe?");
    send(&mut one, "one", &["fruit=plum"], "Blue?");

    daemon.restart();
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let mut plum = session(&daemon, "plum", &["fruit=plum"]);

    assert_eq!(received(&mut pear).0, "Ripe?");
    assert_eq!(received(&mut plum).0, "Blue?");
}

const READ: &str = "receivers: [{ labels: [fruit=pear], read: 2999-01-01T00:00:00Z }]\n";

#[test]
fn message_archiving_cut_off_halfway_is_finished_at_start() {
    let archived = format!("{READ}archived: 2999-01-02T00:00:00Z\n");
    let daemon = Daemon::start_with(|vault| {
        put(
            vault,
            "messages",
            "a",
            &message_file("a", "fruit=pear", READ),
        );
        put(
            vault,
            "messages",
            "b",
            &message_file("b", "fruit=pear", &archived),
        );
    });
    let mut client = daemon.client();

    let a = client.ok("message.get", json!({"id": "a"}));
    let b = client.ok("message.get", json!({"id": "b"}));

    assert!(a["archived"].is_string(), "{a}");
    assert_eq!(b["archived"], "2999-01-02T00:00:00Z");
    for message in [a, b] {
        assert_eq!(kept_in(&daemon, &message), "archive/messages");
    }
}

#[test]
fn message_archiving_goes_by_the_name_of_the_file_and_replaces_none() {
    let mine = "something of mine\n";
    let mut daemon = Daemon::start_with(|vault| {
        put(
            vault,
            "messages",
            "a",
            &message_file("x", "fruit=pear", READ),
        );
        put(
            vault,
            "messages",
            "b",
            &message_file("b", "fruit=pear", READ),
        );
        put(vault, "archive/messages", "b", mine);
    });
    let mut client = daemon.client();

    let x = client.ok("message.get", json!({"id": "x"}));
    let b = client.ok("message.get", json!({"id": "b"}));
    let log = daemon.stderr();

    let in_archive = daemon.vault().join("archive/messages");
    assert_eq!(x["file"], json!(in_archive.join("a.md")));
    assert_eq!(b["file"], json!(daemon.vault().join("messages/b.md")));
    let left = std::fs::read_to_string(in_archive.join("b.md")).unwrap();
    assert_eq!(left, mine);
    assert!(log.contains("messages/b.md"), "{log}");
}

#[test]
fn message_whose_last_read_is_set_by_hand_is_archived() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let _pear = session(&daemon, "pear", &["fruit=pear"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let file = PathBuf::from(sent["file"].as_str().unwrap());

    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        text.replace("read: null", "read: 2026-12-22T10:00:00Z"),
    )
    .unwrap();
    // From the index: reading the file this often would keep the watcher waiting for quiet.
    wait_until("archived", || listed(&mut one, json!({})).is_empty());

    assert_eq!(kept_in(&daemon, &sent), "archive/messages");
    let receivers = get(&mut one, &sent)["receivers"].clone();
    assert_eq!(receivers[0]["read"], "2026-12-22T10:00:00Z");
}

/// `days` ago, as a message file writes a time.
fn days_ago(days: u64) -> String {
    let ago = std::time::Duration::from_secs(days * 24 * 60 * 60);
    humantime::format_rfc3339_seconds(std::time::SystemTime::now() - ago).to_string()
}

#[test]
fn message_archived_over_30_days_ago_is_deleted_at_start_and_nothing_else_is() {
    let (old, recent) = (days_ago(31), days_ago(29));
    let archived = |at: &str| format!("{READ}archived: {at}\n");
    let answered = format!(
        "{}answered: {{ at: {recent}, message: x }}\n",
        archived(&old)
    );
    let unread = format!("receivers: [{{ labels: [fruit=pear] }}]\narchived: {old}\n");
    let files = [
        ("archive/messages", "old", archived(&old)),
        ("archive/messages", "answered-since", answered),
        ("archive/messages", "recent", archived(&recent)),
        ("messages", "held", String::new()),
        ("messages", "unread", unread),
    ];
    let daemon = Daemon::start_with(|vault| {
        for (dir, id, more) in &files {
            put(vault, dir, id, &message_file(id, "fruit=pear", more));
        }
        put(
            vault,
            "archive/messages",
            "malformed",
            "archived: 2001-01-01T00:00:00Z\n",
        );
    });
    let mut client = daemon.client();

    let gone = client.error_code("message.get", json!({"id": "old"}));

    let mut left = Vec::new();
    for dir in ["archive/messages", "messages"] {
        for file in std::fs::read_dir(daemon.vault().join(dir)).unwrap() {
            left.push(file.unwrap().file_name().into_string().unwrap());
        }
    }
    left.sort();
    let kept = ["held.md", "malformed.md", "recent.md", "unread.md"];
    assert_eq!(gone, NOT_FOUND);
    assert_eq!(left, kept);
}

fn ask(client: &mut Client, by: &str, to: &[&str], body: &str) -> Value {
    let params = json!({"by": by, "to": to, "body": body, "expects_answer": true});
    client.ok("message.send", params)
}

fn reply(client: &mut Client, by: &str, to: &Value, body: &str) -> Result<Value, Value> {
    let params = json!({"by": by, "id": to["id"], "body": body});
    client.call("message.reply", params)
}

/// The ids the session `by` still waits on an answer to.
fn unanswered(client: &mut Client, by: &str) -> Vec<String> {
    listed(client, json!({"unanswered": true, "by": by}))
}

#[test]
fn message_reply_answers_the_message_reads_it_and_goes_to_its_senders_set() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["colour=green"]);
    let mut more = session(&daemon, "more", &["colour=green", "fruit=plum"]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let asked = ask(&mut one, "one", &["fruit=pear"], "Ripe?");
    let waited_on = unanswered(&mut one, "one");

    let reply = reply(&mut pear, "pear", &asked, "Yes").unwrap();

    assert_eq!(waited_on, [asked["id"].as_str().unwrap()]);
    assert_eq!(reply["outcome"], "sent");
    assert_eq!(reply["reply_to"], asked["id"]);
    assert_eq!(reply["to"], json!(["colour=green"]));
    assert_eq!(receivers(&reply), [json!(["colour=green"])]);
    assert_eq!(received(&mut one).0, "Yes");
    more.no_event();
    let asked = get(&mut one, &asked);
    let answered = json!({"at": reply["created"], "message": reply["id"]});
    assert_eq!(asked["answered"], answered);
    assert!(asked["receivers"][0]["read"].is_string(), "{asked}");
    assert_eq!(kept_in(&daemon, &asked), "archive/messages");
    assert!(unanswered(&mut one, "one").is_empty());
}

#[test]
fn message_first_reply_from_any_receiver_answers_it_also_once_archived() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["colour=green"]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let mut plum = session(&daemon, "plum", &["fruit=pear", "fruit2=plum"]);
    let asked = ask(&mut one, "one", &["fruit=pear"], "Ripe?");
    read(&mut pear, &asked).unwrap();
    read(&mut plum, &asked).unwrap();
    let archived = get(&mut one, &asked);
    let still_waited_on = unanswered(&mut one, "one");

    let first = reply(&mut plum, "plum", &asked, "Yes").unwrap();
    let second = reply(&mut pear, "pear", &asked, "No").unwrap();

    assert!(archived["archived"].is_string(), "{archived}");
    assert_eq!(still_waited_on, [asked["id"].as_str().unwrap()]);
    assert_eq!(received(&mut one).0, "Yes");
    assert_eq!(received(&mut one).0, "No");
    let after = get(&mut one, &asked);
    assert_eq!(after["answered"]["message"], first["id"]);
    assert_ne!(first["id"], second["id"]);
    assert_eq!(after["archived"], archived["archived"]);
    assert_eq!(kept_in(&daemon, &asked), "archive/messages");
}

#[test]
fn message_reply_to_an_absent_set_waits_for_it_and_for_no_larger_one() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["colour=green"]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let asked = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    one.ok("labels.release", json!({}));

    let reply = reply(&mut pear, "pear", &asked, "Yes").unwrap();
    let mut more = session(&daemon, "more", &["colour=green", "fruit=plum"]);
    let mut next = session(&daemon, "next", &["colour=green"]);

    assert_eq!(reply["outcome"], "waiting");
    assert_eq!(receivers(&reply), [json!(["colour=green"])]);
    more.no_event();
    assert_eq!(received(&mut next).0, "Yes");
    let asked = get(&mut next, &asked);
    assert_eq!(asked["answered"]["message"], reply["id"]);
}

#[test]
fn message_reply_to_a_sender_without_labels_or_a_stated_one_is_only_stored() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let asked = ask(&mut one, "one", &["fruit=pear"], "Ripe?");
    let params = json!({"by": "ann", "stated": true, "to": ["fruit=pear"], "body": "Hi"});
    let stated = one.ok("message.send", params);
    let waited_on = unanswered(&mut one, "one");

    for message in [&asked, &stated] {
        let reply = reply(&mut pear, "pear", message, "Yes").unwrap();

        assert_eq!(reply["outcome"], "stored");
        assert_eq!(reply["receivers"], json!([]));
        assert!(reply["archived"].is_string(), "{reply}");
        assert_eq!(kept_in(&daemon, &reply), "archive/messages");
        let answered = get(&mut one, message)["answered"].clone();
        assert_eq!(answered["message"], reply["id"]);
    }
    one.no_event();
    assert_eq!(waited_on, [asked["id"].as_str().unwrap()]);
    assert!(unanswered(&mut one, "one").is_empty());
}

#[test]
fn message_reply_is_refused_to_who_did_not_receive_the_message_and_writes_nothing() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["fruit=pear"]);
    let mut none = session(&daemon, "none", &[]);
    let mut plum = session(&daemon, "plum", &["fruit=plum"]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let asked = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let blank = json!({"by": "pear", "id": asked["id"], "body": " "});
    let unknown = json!({"by": "pear", "id": "x", "body": "Yes"});

    let by_its_sender = reply(&mut one, "one", &asked, "Yes").unwrap_err();
    let without_labels = reply(&mut none, "none", &asked, "Yes").unwrap_err();
    let by_another = reply(&mut plum, "plum", &asked, "Yes").unwrap_err();

    for error in [by_its_sender, without_labels, by_another] {
        assert_eq!(error["code"], NOT_A_RECEIVER, "{error}");
    }
    assert_eq!(pear.error_code("message.reply", blank), INVALID_PARAMS);
    assert_eq!(pear.error_code("message.reply", unknown), NOT_FOUND);
    assert_eq!(listed(&mut one, json!({})), [asked["id"].as_str().unwrap()]);
    assert_eq!(get(&mut one, &asked)["answered"], Value::Null);
}

#[test]
fn message_replies_go_back_and_forth_between_two_that_share_a_set() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["fruit=pear"]);
    let mut two = session(&daemon, "two", &["fruit=pear"]);
    let asked = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    received(&mut two);

    let yes = reply(&mut two, "two", &asked, "Yes").unwrap();
    let at_one = received(&mut one).0;
    reply(&mut one, "one", &yes, "Thanks").unwrap();

    assert_eq!(at_one, "Yes");
    assert_eq!(received(&mut two).0, "Thanks");
    one.no_event();
    two.no_event();
}

#[test]
fn message_unanswered_is_by_the_senders_set_and_only_what_expects_an_answer() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &["colour=green"]);
    let mut other = session(&daemon, "other", &["colour=red"]);
    let asked = ask(&mut one, "one", &["fruit=pear"], "Ripe?");
    send(&mut one, "one", &["fruit=pear"], "Just so you know");
    ask(&mut other, "other", &["fruit=pear"], "Ripe?");
    one.close();

    let mut next = session(&daemon, "next", &["colour=green"]);
    let mut none = session(&daemon, "one", &[]);
    let nameless = none.error_code("message.list", json!({"unanswered": true}));

    assert_eq!(
        unanswered(&mut next, "next"),
        [asked["id"].as_str().unwrap()]
    );
    assert!(unanswered(&mut none, "none").is_empty());
    assert_eq!(nameless, INVALID_PARAMS);
}

#[test]
fn message_pushed_keeps_the_first_time_for_each_set_and_skips_what_is_gone() {
    let daemon = Daemon::start();
    let mut one = session(&daemon, "one", &[]);
    let mut pear = session(&daemon, "pear", &["fruit=pear"]);
    let _plum = session(&daemon, "plum", &["fruit=pear", "fruit2=plum"]);
    let sent = send(&mut one, "one", &["fruit=pear"], "Ripe?");
    let (first, later) = ("2026-12-22T10:00:00Z", "2026-12-22T11:00:00Z");
    let receipt = |id: &Value, at: &str| json!({"id": id, "labels": ["fruit=pear"], "at": at});

    let gone = receipt(&json!("x"), first);
    let receipts = json!({"receipts": [gone, receipt(&sent["id"], first)]});
    let answer = pear.ok("message.pushed", receipts);
    let again = json!({"receipts": [receipt(&sent["id"], later)]});
    pear.ok("message.pushed", again);
    let no_time = json!({"receipts": [receipt(&sent["id"], "noon")]});

    assert_eq!(answer, Value::Null);
    assert_eq!(pear.error_code("message.pushed", no_time), INVALID_PARAMS);
    let receivers = get(&mut one, &sent)["receivers"].clone();
    assert_eq!(receivers[0]["pushed"], first);
    assert_eq!(receivers[0]["read"], Value::Null);
    assert_eq!(receivers[1]["pushed"], Value::Null);
}
