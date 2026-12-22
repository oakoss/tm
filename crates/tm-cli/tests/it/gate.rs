use std::fs;

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, git, initialized, text, tm};

/// A question main's tm asked before Gates, as `waiting_on` alone, restored
/// from its export: TM-1 waits on kim, TM-2 is free.
#[test]
fn a_question_asked_before_gates_still_waits_and_is_answered() {
    let scratch = Scratch::new();
    let repo = scratch.0.join("restored");
    fs::create_dir_all(repo.join(".config")).unwrap();
    git(&scratch, &repo, &["init", "--quiet"]);
    fs::write(
        repo.join(".config/tm.toml"),
        "workspace = \"01a29a53-5ca3-7163-9b93-770484916227\"\nproject = \"TM\"\n",
    )
    .unwrap();
    let fixture = format!(
        "{}/tests/fixtures/question-before-gates.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let restored = tm(&scratch, &repo, &["import", &fixture]);
    assert!(restored.status.success(), "{restored:?}");
    let run = |args: &[&str]| text(&tm(&scratch, &repo, args).stdout);

    assert_eq!(run(&["ready"]), "TM-2  todo  none  free\n");
    assert!(
        run(&["list", "is:blocked"])
            .contains("TM-1  todo  none  asked before Gates  [blocked by a Gate on kim's answer]"),
        "a wait from before Gates counts as blocked"
    );
    assert!(run(&["list", "waiting_on:kim"]).starts_with("TM-1"));
    for value in ["true", "false"] {
        let set = format!("archived={value}");
        let edited = tm(&scratch, &repo, &["edit", "TM-1", "--set", &set]);
        assert!(edited.status.success(), "{edited:?}");
        let listed = run(&["list", "archived:true,false", "waiting_on:kim"]);
        assert!(listed.starts_with("TM-1"), "{listed}");
        assert_eq!(listed.contains("[blocked by"), value == "false", "{listed}");
    }
    let answered = tm(&scratch, &repo, &["answer", "TM-1", "SQLite"]);
    assert!(answered.status.success(), "{answered:?}");
    assert_eq!(run(&["list", "is:blocked"]), "no Issues match\n");
    assert!(run(&["ready"]).contains("TM-1"));
}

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

    let lift = json(&["gate", "TM-1", "--lift", end]);
    assert_eq!(lift["data"]["gate"]["holds"], false, "{lift}");
    assert!(run(&["ready"]).contains("TM-1"));
    let history = run(&["history", "TM-1"]);
    assert!(
        history.contains(&format!("added Gate {end}: waits until "))
            && history.contains(&format!("lifted Gate {end}")),
        "{history}"
    );
    let undone = run(&["undo", lift["data"]["batch"].as_str().unwrap()]);
    assert!(
        undone.contains(&format!("Gate {end}: put back")),
        "{undone}"
    );
}

#[test]
fn a_short_list_passes_over_a_timer_gated_issue_as_gated() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    for args in [
        &["shortlist", "create", "next", "--actor", "@me"][..],
        &["shortlist", "add", "next", "TM-1"],
        &["gate", "TM-1", "--until", "1d"],
    ] {
        let out = tm(&scratch, &repo, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    let shown = text(&tm(&scratch, &repo, &["shortlist"]).stdout);
    assert!(shown.contains("gated"), "{shown}");
}

#[test]
fn a_question_holds_its_issue_as_a_gate_only_an_answer_lifts() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let asked = tm(&scratch, &repo, &["ask", "TM-1", "Which?", "--of", "kim"]);
    assert!(asked.status.success(), "{asked:?}");
    let listed = text(&tm(&scratch, &repo, &["list", "is:blocked"]).stdout);
    assert!(
        listed.contains("[blocked by a Gate on kim's answer]"),
        "{listed}"
    );
    let shown: Value =
        serde_json::from_slice(&tm(&scratch, &repo, &["--json", "show", "TM-1"]).stdout).unwrap();
    let gate = &shown["data"]["gates"][0];
    assert_eq!(gate["type"], "human", "{shown}");
    let id = gate["id"].as_str().unwrap();
    let out = tm(&scratch, &repo, &["--json", "gate", "TM-1", "--lift", id]);
    let refused: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(refused["error"], "invalid_value", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("tm answer or tm withdraw settles it"),
        "{refused}"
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
