use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, initialized, text, tm};

#[test]
fn a_gate_holds_an_issue_back_until_lifted() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["gated", "free"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    drop(store);
    let json = |args: &[&str]| -> Value {
        let out = tm(&scratch, &repo, &[&["--json"], args].concat());
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let run = |args: &[&str]| text(&tm(&scratch, &repo, args).stdout);

    let added = json(&["gate", "TM-1", "--until", "2d"]);
    let id = added["data"]["gate"]["id"]
        .as_str()
        .unwrap()
        .replace('-', "");
    let end = &id[id.len() - 12..];
    assert_eq!(added["data"]["gate"]["holds"], true, "{added}");

    assert!(!run(&["ready"]).contains("TM-1"));
    let listed = run(&["list", "is:blocked"]);
    assert!(
        listed.starts_with("TM-1") && listed.contains("[blocked by a Gate until "),
        "{listed}"
    );
    assert!(
        run(&["show", "TM-1"]).contains("Gate: holds it back until "),
        "show lists the Gate"
    );
    let next = json(&["next"]);
    assert_eq!(next["data"]["key"], "TM-2", "{next}");
    let started = tm(&scratch, &repo, &["--json", "start", "TM-1"]);
    let refused: Value = serde_json::from_slice(&started.stdout).unwrap();
    assert_eq!(refused["error"], "gated", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains(&format!("tm gate TM-1 --lift {end}")),
        "{refused}"
    );

    json(&["gate", "TM-1", "--lift", end]);
    assert!(run(&["ready"]).contains("TM-1"));
    let history = run(&["history", "TM-1"]);
    assert!(
        history.contains(&format!("added Gate {end}: waits until "))
            && history.contains(&format!("lifted Gate {end}")),
        "{history}"
    );
}

#[test]
fn gate_refuses_a_time_already_past() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let out = tm(
        &scratch,
        &repo,
        &["--json", "gate", "TM-1", "--until", "2020-01-01"],
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "invalid_value", "{doc}");
    assert_eq!(doc["reason"], "is already past", "{doc}");
}
