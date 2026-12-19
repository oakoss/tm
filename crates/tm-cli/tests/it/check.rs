use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, initialized, text, tm, tm_piped};

#[test]
fn checks_are_added_ticked_removed_and_undone() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let json = |args: &[&str]| -> Value {
        let out = tm(&scratch, &repo, &[&["--json"], args].concat());
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let added = json(&["check", "TM-1", "tests pass"]);
    let id = added["data"]["check"]["id"]
        .as_str()
        .unwrap()
        .replace('-', "");
    let end = &id[id.len() - 12..];
    let piped = tm_piped(&scratch, &repo, &["check", "TM-1", "-"], "docs updated\n");
    assert!(piped.status.success(), "{piped:?}");
    let undone = json(&["check", "TM-1", "added then undone"]);
    json(&["undo", undone["data"]["batch"].as_str().unwrap()]);

    let ticked = json(&["check", "TM-1", "--tick", end]);
    assert_eq!(ticked["data"]["check"]["done"], true, "{ticked}");
    let again = tm(&scratch, &repo, &["check", "TM-1", "--tick", end]);
    assert_eq!(text(&again.stdout), "TM-1: nothing changed\n", "{again:?}");
    let again = json(&["check", "TM-1", "--tick", end]);
    assert_eq!(again["data"]["batch"], Value::Null, "{again}");
    assert_eq!(again["data"]["check"]["done"], true, "{again}");
    let shown = tm(&scratch, &repo, &["show", "TM-1"]);
    let lines = format!("Checks (1 of 2 done):\n  [x] tests pass  ({end})\n  [ ] docs updated  (");
    assert!(text(&shown.stdout).contains(&lines), "{shown:?}");

    let batch = ticked["data"]["batch"].as_str().unwrap().to_owned();
    json(&["undo", &batch]);
    let checks = json(&["show", "TM-1"])["data"]["checks"].clone();
    assert_eq!(checks[0]["done"], false, "{checks}");

    let removed = json(&["check", "TM-1", "--remove", end]);
    assert_eq!(
        removed["data"]["check"]["id"], added["data"]["check"]["id"],
        "{removed}"
    );
    assert_eq!(
        removed["data"]["checks"].as_array().unwrap().len(),
        1,
        "{removed}"
    );
    let batch = removed["data"]["batch"].as_str().unwrap().to_owned();
    json(&["undo", &batch]);
    let checks = json(&["show", "TM-1"])["data"]["checks"].clone();
    assert_eq!(
        checks.as_array().unwrap().len(),
        2,
        "removed and brought back: {checks}"
    );

    let history = tm(&scratch, &repo, &["history", "TM-1"]);
    let history = text(&history.stdout);
    for line in [
        format!("added Check {end}: tests pass"),
        format!("ticked Check {end}"),
        format!("unticked Check {end}"),
        format!("removed Check {end}"),
        format!("brought back Check {end}"),
    ] {
        assert!(history.contains(&line), "{line}: {history}");
    }
}

#[test]
fn a_blank_check_or_one_the_issue_lacks_is_refused() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let blank = tm(&scratch, &repo, &["check", "TM-1", " "]);
    assert!(!blank.status.success(), "{blank:?}");
    assert!(
        text(&blank.stderr).contains("a Check cannot be blank"),
        "{blank:?}"
    );
    let missing = tm(
        &scratch,
        &repo,
        &["check", "TM-1", "--tick", "0123456789ab"],
    );
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        text(&missing.stderr).contains("no Check on TM-1 starts or ends with 0123456789ab"),
        "{missing:?}"
    );
}
