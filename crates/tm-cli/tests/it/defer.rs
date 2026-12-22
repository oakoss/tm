use std::path::PathBuf;

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, initialized, text, tm};

struct Repo {
    scratch: Scratch,
    dir: PathBuf,
}

impl Repo {
    /// Tasks TM-1 up to the number of `titles`.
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
    assert!(!repo.run(&["ready"]).contains("TM-1"));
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
}

#[test]
fn defer_refuses_work_begun_finished_or_archived() {
    for (args, state) in [
        (&["move", "TM-1", "in_progress"][..], "in_progress"),
        (&["move", "TM-1", "done"], "done"),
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
fn a_short_list_passes_over_a_snoozed_issue() {
    let repo = Repo::with(&["t"]);
    repo.run(&["shortlist", "create", "next", "--actor", "@me"]);
    repo.run(&["shortlist", "add", "next", "TM-1"]);
    repo.run(&["defer", "TM-1", "--until", "1d"]);
    let shown = repo.run(&["shortlist"]);
    assert!(shown.contains("snoozed"), "{shown}");
}
