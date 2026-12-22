//! `labels.*` against a real loomd on a temp socket, through the harness in `common`.

mod common;

use std::time::Instant;

use common::*;
use serde_json::{Value, json};

const INVALID_PARAMS: i64 = -32602;
const LABELS_HELD: i64 = -32016;

fn take(client: &mut Client, by: &str, labels: &[&str]) -> Result<Value, Value> {
    client.call("labels.take", json!({"labels": labels, "by": by}))
}

fn take_exclusive(client: &mut Client, by: &str, labels: &[&str]) -> Result<Value, Value> {
    client.call(
        "labels.take",
        json!({"labels": labels, "exclusive": true, "by": by}),
    )
}

/// Who holds all of `labels`, in the order loomd lists them.
fn holders(client: &mut Client, labels: &[&str]) -> Vec<String> {
    let listed = client.ok("labels.list", json!({"labels": labels}));
    let by = |holder: &Value| holder["by"].as_str().unwrap().to_owned();
    listed.as_array().unwrap().iter().map(by).collect()
}

/// Waits until `holders` answers `expected`, since loomd learns of a closed connection on its own.
fn wait_for_holders(client: &mut Client, labels: &[&str], expected: &[&str]) {
    let deadline = Instant::now() + WAIT;
    while holders(client, labels) != expected {
        assert!(Instant::now() < deadline, "{:?}", holders(client, labels));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn labels_taken_are_listed_with_who_holds_them_and_since_when() {
    let daemon = Daemon::start();
    let mut client = daemon.client();

    let taken = take(&mut client, "one", &["fruit=pear", "colour=green"]).unwrap();
    let listed = daemon.client().ok("labels.list", json!({}));

    let since = taken["since"].as_str().unwrap();
    assert!(since.len() == 20 && since.ends_with('Z'), "{since}");
    assert_eq!(
        taken,
        json!({"by": "one", "labels": ["colour=green", "fruit=pear"], "exclusive": false,
               "since": since})
    );
    assert_eq!(listed, json!([taken]));
}

#[test]
fn labels_list_gives_the_connections_holding_all_the_named_ones() {
    let daemon = Daemon::start();
    let [mut one, mut two, mut three] = [daemon.client(), daemon.client(), daemon.client()];
    take(&mut one, "one", &["colour=green", "fruit=pear"]).unwrap();
    take(&mut two, "two", &["colour=green"]).unwrap();
    take(&mut three, "three", &["colour=greenish", "fruit=pear"]).unwrap();

    let green = holders(&mut one, &["colour=green"]);
    let green_pear = holders(&mut one, &["fruit=pear", "colour=green"]);
    let all = holders(&mut one, &[]);
    let none = holders(&mut one, &["colour=red"]);

    assert_eq!(green, ["one", "two"]);
    assert_eq!(green_pear, ["one"]);
    assert_eq!(all, ["one", "two", "three"]);
    assert!(none.is_empty(), "{none:?}");
}

#[test]
fn labels_exclusive_take_is_refused_while_others_hold_the_identical_set() {
    let daemon = Daemon::start();
    let [mut one, mut two, mut three] = [daemon.client(), daemon.client(), daemon.client()];
    take(&mut one, "one", &["colour=green", "fruit=pear"]).unwrap();
    take(&mut two, "two", &["fruit=pear", "colour=green"]).unwrap();

    let refused = take_exclusive(&mut three, "three", &["fruit=pear", "colour=green"]);
    let part = take_exclusive(&mut three, "three", &["fruit=pear"]);

    let error = refused.unwrap_err();
    assert_eq!(error["code"], LABELS_HELD);
    assert_eq!(
        error["message"],
        "one and 1 more hold colour=green fruit=pear, so they cannot be taken exclusively"
    );
    assert_eq!(part.unwrap()["exclusive"], true);
}

#[test]
fn labels_held_exclusively_are_refused_to_any_other_take() {
    let daemon = Daemon::start();
    let [mut one, mut two] = [daemon.client(), daemon.client()];
    take_exclusive(&mut one, "one", &["colour=green"]).unwrap();

    let shared = take(&mut two, "two", &["colour=green"]).unwrap_err();
    let exclusive = take_exclusive(&mut two, "two", &["colour=green"]).unwrap_err();
    let more = take(&mut two, "two", &["colour=green", "fruit=pear"]);

    for error in [shared, exclusive] {
        assert_eq!(error["code"], LABELS_HELD);
        assert_eq!(error["message"], "one holds colour=green exclusively");
    }
    assert!(more.is_ok(), "{more:?}");
}

#[test]
fn labels_take_replaces_the_set_held_and_a_refused_one_leaves_none() {
    let daemon = Daemon::start();
    let [mut one, mut two] = [daemon.client(), daemon.client()];
    take_exclusive(&mut one, "one", &["colour=green"]).unwrap();
    take(&mut two, "two", &["colour=red"]).unwrap();

    take(&mut two, "two", &["fruit=pear"]).unwrap();
    let red = holders(&mut one, &["colour=red"]);
    let pear = holders(&mut one, &["fruit=pear"]);
    take(&mut two, "two", &["colour=green"]).unwrap_err();
    let after_refusal = holders(&mut one, &[]);

    assert!(red.is_empty(), "{red:?}");
    assert_eq!(pear, ["two"]);
    assert_eq!(after_refusal, ["one"]);
}

#[test]
fn labels_take_ignores_the_connections_own_hold() {
    let daemon = Daemon::start();
    let [mut one, mut two] = [daemon.client(), daemon.client()];
    take(&mut one, "one", &["colour=green"]).unwrap();

    let exclusive = take_exclusive(&mut one, "one", &["colour=green"]).unwrap();
    let shared = take(&mut one, "one", &["colour=green"]).unwrap();
    let joined = take(&mut two, "two", &["colour=green"]);
    let contested = take_exclusive(&mut one, "one", &["colour=green"]);

    assert_eq!(exclusive["exclusive"], true);
    assert_eq!(shared["exclusive"], false);
    assert!(joined.is_ok(), "{joined:?}");
    assert_eq!(contested.unwrap_err()["code"], LABELS_HELD);
}

#[test]
fn labels_are_free_after_a_release_and_after_the_connection_closes() {
    let daemon = Daemon::start();
    let [mut one, mut two] = [daemon.client(), daemon.client()];
    take_exclusive(&mut one, "one", &["colour=green"]).unwrap();

    let released = one.ok("labels.release", json!({}));
    let again = one.ok("labels.release", json!({}));
    take_exclusive(&mut two, "two", &["colour=green"]).unwrap();
    two.close();
    wait_for_holders(&mut one, &[], &[]);

    assert_eq!(released, Value::Null);
    assert_eq!(again, Value::Null);
    assert!(take_exclusive(&mut one, "one", &["colour=green"]).is_ok());
}

#[test]
fn labels_named_as_a_parameter_that_takes_a_repo_are_left_alone() {
    let daemon = Daemon::start();
    let repo = Repo::new("shop");
    let label = format!("repo={}", repo.worktree());
    let mut client = daemon.client();

    let taken = take(&mut client, "one", &[&label]).unwrap();

    assert_eq!(taken["labels"], json!([label]));
}

#[test]
fn labels_that_are_malformed_are_refused_and_change_nothing() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    take(&mut client, "one", &["colour=green"]).unwrap();
    let long_key = format!("{}=x", "k".repeat(65));
    let long_value = format!("k={}", "v".repeat(129));
    let many: Vec<String> = (0..17).map(|i| format!("k{i}=x")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let malformed: [&[&str]; 11] = [
        &[],
        &["exclusive"],
        &["=green"],
        &["colour="],
        &["Colour=green"],
        &["colour=light green"],
        &["colour=gr\u{7}een"],
        &["colour=green", "colour=red"],
        &[&long_key],
        &[&long_value],
        &many,
    ];

    for labels in malformed {
        let error = take(&mut client, "one", labels).unwrap_err();
        assert_eq!(error["code"], INVALID_PARAMS, "{labels:?}: {error}");
    }
    let listed = client.error_code("labels.list", json!({"labels": ["colour"]}));

    assert_eq!(listed, INVALID_PARAMS);
    assert_eq!(holders(&mut client, &["colour=green"]), ["one"]);
}

#[test]
fn labels_take_every_character_and_size_the_format_allows() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let longest = format!("{}={}", "k".repeat(64), "v".repeat(128));
    let mut labels = vec!["a-b_c.9=x/y=z:É".to_owned(), longest];
    labels.extend((0..14).map(|i| format!("n{i:02}=x")));

    let given: Vec<&str> = labels.iter().map(String::as_str).collect();
    let taken = take(&mut client, "one", &given).unwrap();

    assert_eq!(taken["labels"].as_array().unwrap().len(), 16);
    assert_eq!(taken["labels"][0], "a-b_c.9=x/y=z:É");
}
