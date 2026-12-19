use std::process::Stdio;

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, doc, initialized, text, tm, tm_command, tm_piped};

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

    let edited = json(&["check", "TM-1", "--edit", end, "tests pass on CI"]);
    assert_eq!(
        edited["data"]["check"]["text"], "tests pass on CI",
        "{edited}"
    );
    let same = tm(
        &scratch,
        &repo,
        &["check", "TM-1", "--edit", end, "tests pass on CI"],
    );
    assert_eq!(text(&same.stdout), "TM-1: nothing changed\n", "{same:?}");
    let undone = json(&["undo", edited["data"]["batch"].as_str().unwrap()]);
    assert_eq!(
        undone["data"]["restored"][0]["from"], "tests pass on CI",
        "{undone}"
    );
    for flag in ["--tick", "--untick", "--remove"] {
        let both = tm(
            &scratch,
            &repo,
            &["check", "TM-1", "--edit", end, flag, end],
        );
        assert_eq!(both.status.code(), Some(2), "--edit with {flag}: {both:?}");
    }
    let checks = json(&["show", "TM-1"])["data"]["checks"].clone();
    assert_eq!(
        checks[0]["text"], "tests pass",
        "the first text is back: {checks}"
    );

    let history = tm(&scratch, &repo, &["history", "TM-1"]);
    let history = text(&history.stdout);
    for line in [
        format!("added Check {end}: tests pass"),
        format!("ticked Check {end}"),
        format!("unticked Check {end}"),
        format!("removed Check {end}"),
        format!("brought back Check {end}"),
        format!("edited Check {end}: tests pass on CI"),
    ] {
        assert!(history.contains(&line), "{line}: {history}");
    }
}

#[test]
fn a_claim_keeps_another_agent_session_off_the_checks() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let in_session = |session: &str, args: &[&str]| {
        tm_command()
            .args(args)
            .current_dir(&repo)
            .env("TM_HOME", scratch.home())
            .env("TM_ACTOR", "jace")
            .env("TM_AGENT", "claude")
            .env("TM_SESSION", session)
            .env("GIT_CONFIG_GLOBAL", scratch.git_config())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let out = in_session("session-one-id", &["claim", "TM-1"]);
    assert!(out.status.success(), "{out:?}");
    let out = in_session(
        "session-one-id",
        &["--json", "check", "TM-1", "holder's own"],
    );
    assert!(out.status.success(), "{out:?}");
    let own = doc(&out)["data"]["check"]["id"]
        .as_str()
        .unwrap()
        .replace('-', "");

    // Refused before stdin is read, which would otherwise be blank here.
    let out = in_session("session-two-id", &["--json", "check", "TM-1", "-"]);
    assert_eq!(doc(&out)["error"], "already_claimed", "{out:?}");
    let out = in_session("session-two-id", &["check", "TM-1", "--untick", &own]);
    assert_eq!(text(&out.stdout), "TM-1: nothing changed\n", "{out:?}");

    let out = in_session("session-two-id", &["--json", "check", "TM-1", "other"]);
    assert_eq!(doc(&out)["error"], "already_claimed", "{out:?}");
    let message = doc(&out)["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("tm check --force writes it anyway"),
        "{message}"
    );
    let out = in_session("session-two-id", &["check", "TM-1", "other", "--force"]);
    assert!(out.status.success(), "{out:?}");

    let human = tm(&scratch, &repo, &["check", "TM-1", "from jace"]);
    assert!(human.status.success(), "{human:?}");
    assert!(text(&human.stderr).contains("session-one-id"), "{human:?}");
    let human = tm(
        &scratch,
        &repo,
        &["check", "TM-1", "--edit", &own, "jace's words"],
    );
    assert!(human.status.success(), "{human:?}");
    assert!(
        text(&human.stderr).contains("session-one-id"),
        "an edit warns too: {human:?}"
    );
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
