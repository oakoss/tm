use std::path::PathBuf;

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, initialized, jace, text, tm};

struct Repo {
    scratch: Scratch,
    dir: PathBuf,
}

impl Repo {
    fn with(titles: &[&str]) -> Self {
        let scratch = Scratch::new();
        let (dir, mut store, project) = initialized(&scratch);
        for title in titles {
            store
                .create_issue(&Actor::human("jace"), project, "task", title)
                .unwrap();
        }
        Self { scratch, dir }
    }

    fn run(&self, args: &[&str]) -> String {
        let out = tm(&self.scratch, &self.dir, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        text(&out.stdout)
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(&[&["--json"], args].concat())).unwrap()
    }

    fn refused(&self, args: &[&str]) -> Value {
        let out = tm(&self.scratch, &self.dir, &[&["--json"], args].concat());
        assert!(!out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn a_deferred_issue_leaves_the_queue_until_cleared() {
    let repo = Repo::with(&["snoozed", "free"]);
    let said = repo.run(&["defer", "TM-1", "--until", "2099-01-05T12:00:00Z"]);
    assert!(
        said.starts_with("TM-1 is snoozed until 2099-01-05 "),
        "{said}"
    );
    assert!(repo.run(&["ready"]).starts_with("TM-2"));
    let shown = repo.run(&["show", "TM-1"]);
    assert!(shown.contains("\nsnooze: until 2099-01-05 "), "{shown}");
    let shown = repo.json(&["show", "TM-1"]);
    assert_eq!(shown["data"]["snoozed"], true);
    assert_eq!(shown["data"]["fields"]["snooze"], "2099-01-05T12:00:00Z");
    assert_eq!(repo.json(&["next"])["data"]["key"], "TM-2");

    let cleared = repo.run(&["defer", "TM-1", "--clear"]);
    assert!(
        cleared.starts_with("TM-1 is no longer snoozed\n"),
        "{cleared}"
    );
    assert!(repo.run(&["ready"]).contains("TM-1"));
    let again = repo.json(&["defer", "TM-1", "--clear"]);
    assert_eq!(again["data"]["batch"], Value::Null, "{again}");
}

#[test]
fn starting_a_deferred_issue_ends_its_snooze_and_says_so() {
    let repo = Repo::with(&["t"]);
    repo.run(&["defer", "TM-1", "--until-activity"]);
    let started = repo.run(&["start", "TM-1"]);
    assert!(
        started.contains("TM-1  snooze: activity → (none)\n"),
        "{started}"
    );
    let shown = repo.json(&["show", "TM-1"]);
    assert_eq!(shown["data"]["fields"].get("snooze"), None, "{shown}");
    repo.run(&["undo"]);
    let shown = repo.run(&["show", "TM-1"]);
    assert!(
        shown.contains("\nsnooze: until its next activity\n"),
        "{shown}"
    );
}

#[test]
fn a_comment_ends_a_snooze_until_activity() {
    let repo = Repo::with(&["t"]);
    repo.run(&["defer", "TM-1", "--until-activity"]);
    assert!(!repo.run(&["ready"]).contains("TM-1"));
    repo.run(&["comment", "TM-1", "news"]);
    assert!(repo.run(&["ready"]).contains("TM-1"));
    let shown = repo.run(&["show", "TM-1"]);
    assert!(
        shown.contains("\nsnooze: ended, was until its next activity\n"),
        "{shown}"
    );
    assert_eq!(repo.json(&["show", "TM-1"])["data"]["snoozed"], false);
    assert!(!repo.run(&["list"]).contains("[snoozed"));
    let listed = repo.json(&["list"])["data"]["issues"][0].clone();
    assert_eq!(listed.get("snoozed"), None, "{listed}");
}

#[test]
fn archiving_suspends_a_snooze_without_ending_it() {
    let repo = Repo::with(&["t"]);
    repo.run(&["defer", "TM-1", "--until", "2099-01-05T12:00:00Z"]);
    repo.run(&["edit", "TM-1", "--set", "archived=true"]);
    let shown = repo.run(&["show", "TM-1"]);
    assert!(shown.contains("\nsnooze: until 2099-01-05 "), "{shown}");
    assert_eq!(repo.json(&["show", "TM-1"])["data"]["snoozed"], false);
    repo.run(&["edit", "TM-1", "--set", "archived=false"]);
    assert_eq!(repo.json(&["show", "TM-1"])["data"]["snoozed"], true);
}

#[test]
fn a_date_is_its_start_in_local_time() {
    let repo = Repo::with(&["t"]);
    let out = jace(
        &repo.scratch,
        &repo.dir,
        &["--json", "defer", "TM-1", "--until", "2099-01-05"],
    )
    .env("TZ", "America/Chicago")
    .output()
    .unwrap();
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(said["data"]["snooze"], "2099-01-05T06:00:00Z", "{said}");
}

#[test]
fn defer_refuses_work_begun_finished_or_archived() {
    for (args, state) in [
        (&["move", "TM-1", "in_progress"][..], "in_progress"),
        (&["move", "TM-1", "done"], "done"),
        (&["move", "TM-1", "triage"], "triage"),
        (&["edit", "TM-1", "--set", "archived=true"], "archived"),
    ] {
        let repo = Repo::with(&["t"]);
        repo.run(args);
        let refused = repo.refused(&["defer", "TM-1", "--until", "3d"]);
        assert_eq!(refused["error"], "invalid_value", "{refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(
            message.ends_with(&format!("the Issue is {state}")),
            "{message}"
        );
    }
}

#[test]
fn defer_takes_one_end_and_only_defer_sets_the_field() {
    let repo = Repo::with(&["t"]);
    for args in [
        &["defer", "TM-1"][..],
        &["defer", "TM-1", "--clear", "--until", "3d"],
        &["defer", "TM-1", "--until", "2020-01-01"],
    ] {
        repo.refused(args);
    }
    for args in [
        &["edit", "TM-1", "--set", "snooze=activity"][..],
        &["edit", "TM-1", "--unset", "snooze"],
        &["create", "--title", "u", "--set", "snooze=activity"],
        &["move", "TM-1", "todo", "--set", "snooze=activity"],
    ] {
        let refused = repo.refused(args).to_string();
        assert!(refused.contains("tm defer"), "{args:?}: {refused}");
    }
}

#[test]
fn list_marks_a_snoozed_issue_and_ready_and_prime_count_it() {
    let repo = Repo::with(&["until a time", "until activity", "free"]);
    assert!(!repo.run(&["ready"]).contains("snoozed"));
    repo.run(&["defer", "TM-1", "--until", "2099-01-05T12:00:00Z"]);
    repo.run(&["defer", "TM-2", "--until-activity"]);

    let listed = repo.run(&["list", "is:snoozed"]);
    for marked in [
        "until a time  [snoozed until 2099-01-05 ",
        "until activity  [snoozed until its next activity]\n",
    ] {
        assert!(listed.contains(marked), "{listed}");
    }
    assert_eq!(listed.lines().count(), 2, "{listed}");
    let rest = repo.run(&["list", "-is:snoozed"]);
    assert_eq!(rest, "TM-3  todo  none  free\n");
    let issue = |filter| repo.json(&["list", filter])["data"]["issues"][0].clone();
    assert_eq!(issue("is:snoozed")["snoozed"], true);
    assert_eq!(issue("-is:snoozed").get("snoozed"), None);

    let line = "2 snoozed (tm list is:snoozed); TM-1 is back 2099-01-05 ";
    for command in ["ready", "prime"] {
        let text = repo.run(&[command]);
        assert!(text.contains(line), "{command}: {text}");
    }
    let snoozed = repo.json(&["ready"])["data"]["snoozed"].clone();
    assert_eq!(snoozed["total"], 2);
    assert_eq!(snoozed["next"]["key"], "TM-1");
    assert_eq!(snoozed["next"]["until"], "2099-01-05T12:00:00Z");

    repo.run(&["move", "TM-3", "done"]);
    for args in [&["next"][..], &["next", "--peek"]] {
        let text = repo.run(args);
        assert!(text.starts_with("nothing is ready "), "{args:?}: {text}");
        assert!(text.contains(line), "{args:?}: {text}");
        assert_eq!(repo.json(args)["data"]["snoozed"], snoozed, "{args:?}");
    }

    repo.run(&["defer", "TM-1", "--clear"]);
    let ready = repo.run(&["ready"]);
    assert!(
        ready.ends_with("\n1 snoozed (tm list is:snoozed)\n"),
        "{ready}"
    );
    assert_eq!(repo.json(&["next", "--peek"])["data"]["key"], "TM-1");
}

#[test]
fn an_issue_both_gated_and_snoozed_shows_both() {
    let repo = Repo::with(&["t"]);
    repo.run(&["gate", "TM-1", "--until", "2099-02-05"]);
    repo.run(&["defer", "TM-1", "--until", "2099-01-05"]);
    let listed = repo.run(&["list"]);
    let shown = repo.run(&["show", "TM-1"]);
    for (text, marks) in [
        (&listed, ["[blocked by a Gate until ", "[snoozed until "]),
        (&shown, ["\nGate: holds it back until ", "\nsnooze: until "]),
    ] {
        assert!(marks.iter().all(|mark| text.contains(mark)), "{text}");
    }
}

#[test]
fn a_short_list_passes_over_a_snoozed_issue() {
    let repo = Repo::with(&["t"]);
    repo.run(&["shortlist", "create", "next", "--actor", "@me"]);
    repo.run(&["shortlist", "add", "next", "TM-1"]);
    repo.run(&["defer", "TM-1", "--until", "1d"]);
    let shown = repo.run(&["shortlist"]);
    assert!(shown.contains("snoozed"), "{shown}");
    let peeked = repo.run(&["next", "--peek"]);
    assert_eq!(peeked.matches("snoozed").count(), 1, "{peeked}");
}
