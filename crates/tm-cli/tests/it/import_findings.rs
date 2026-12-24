//! `tm import --findings`: a review's Findings, whole and once (ADR 0024).

use std::fs;
use std::path::PathBuf;
use std::process::Output;

use serde_json::{Value, json};
use tm_core::Actor;
use tm_store::Store;
use tm_store::workspace::{RepoFile, Workspace};

use crate::support::{Scratch, data, doc, initialized, ok, text, tm, tm_piped, workspace_dir};

/// What the reviews of TM-273 and TM-274 found, with this repo's Keys.
const REVIEW: &str = concat!(
    r#"{"_type":"review","id":"review:1","issue":"TM-1","commit":"fdb8bf3","at":"2026-12-22T23:20:00Z"}"#,
    "\n",
    r#"{"_type":"finding","text":"The ADR says --strict fails on Issues it could not check; it fails only when none could be checked","places":[{"path":"docs/decisions/0011.md","lines":{"first":37,"last":37}},{"path":"crates/tm-cli/src/doctor.rs","lines":{"first":96,"last":96},"quoted":"/// `strict` counts Violations"}],"severity":"high","reviewers":["code-reviewer"],"state":"fixed","fixed_in":"3911d59"}"#,
    "\n",
    r#"{"_type":"finding","text":"\"No Issue checked at all\" also describes a Project with no Issues","places":[{"path":"docs/decisions/0011.md"}],"severity":"low","state":"accepted","reason":"the help words it correctly"}"#,
    "\n\n",
    r#"{"_type":"finding","text":"The refusal says the Status requires every field","places":[{"path":"crates/tm-store/src/lib.rs"}],"issue":"TM-2","suggestion":"say it needs them"}"#,
    "\n",
);

/// The warning for a review sent again with one Finding the Project lacks.
const NOT_HELD: &str = "1 of its Findings are not held, as an undo removed them or the review has changed; to add them, send them alone under a new id";

struct Repo {
    scratch: Scratch,
    dir: PathBuf,
}

impl Repo {
    /// A repo with Issues TM-1 and TM-2.
    fn new() -> Self {
        let scratch = Scratch::new();
        let (dir, store, _) = initialized(&scratch);
        drop(store);
        let repo = Self { scratch, dir };
        for title in ["one", "two"] {
            ok(repo.run(&["create", "--type", "task", "--title", title]));
        }
        repo
    }

    /// The Finding [`saying`] adds.
    fn only(&self) -> Value {
        let all = data(&self.run(&["--json", "findings", "--state", "all"]));
        assert_eq!(all["total"], 1, "{all}");
        all["findings"][0].clone()
    }

    fn settle(&self, verb: &str) {
        let only = self.only();
        ok(self.run(&["finding", verb, only["id"].as_str().unwrap()]));
    }

    fn run(&self, args: &[&str]) -> Output {
        tm(&self.scratch, &self.dir, args)
    }

    fn send(&self, review: &str) -> Output {
        tm_piped(
            &self.scratch,
            &self.dir,
            &["--json", "import", "--findings", "-"],
            review,
        )
    }

    /// Each Finding's first words, state and Issue, the newest first.
    fn held(&self) -> Vec<(String, String, Value)> {
        let all = data(&self.run(&["--json", "findings", "--state", "all"]));
        let held = all["findings"].as_array().unwrap().iter();
        held.map(|held| {
            let words = held["text"].as_str().unwrap().split(' ').take(2);
            (
                words.collect::<Vec<_>>().join(" "),
                held["state"].as_str().unwrap().to_owned(),
                held["issue"]["key"].clone(),
            )
        })
        .collect()
    }
}

/// A review `id` saying one thing of one file.
fn saying(id: &str, state: &str) -> String {
    let extra = match state {
        "accepted" | "rebutted" => r#","reason":"why""#,
        "deferred" => r#","deferred_to":"TM-2""#,
        _ => "",
    };
    format!(
        "{{\"_type\":\"review\",\"id\":\"{id}\"}}\n{{\"_type\":\"finding\",\"text\":\"it leaks\",\"places\":[{{\"path\":\"a.rs\"}}],\"state\":\"{state}\"{extra}}}\n"
    )
}

#[test]
fn a_review_is_imported_whole_once_and_undone_with_one_undo() {
    let repo = Repo::new();
    let dry = tm_piped(
        &repo.scratch,
        &repo.dir,
        &["--json", "import", "--findings", "-", "--dry-run"],
        REVIEW,
    );
    let dry = data(&dry);
    assert_eq!((&dry["added"], &dry["dry_run"]), (&json!(3), &json!(true)));
    assert_eq!(dry["findings"][0]["finding"], Value::Null);
    assert_eq!(repo.held(), [], "a dry run writes nothing");

    let imported = data(&repo.send(REVIEW));
    assert_eq!(imported["added"], 3, "{imported}");
    assert_eq!(imported["findings"][2]["line"], 5);
    let row = |words: &str, state: &str, issue: &str| (words.into(), state.into(), json!(issue));
    let mut held = repo.held();
    held.sort_by_key(|(words, ..)| words.clone());
    let all = [
        row("\"No Issue", "accepted", "TM-1"),
        row("The ADR", "fixed", "TM-1"),
        row("The refusal", "open", "TM-2"),
    ];
    assert_eq!(held, all);
    let fixed = data(&repo.run(&["--json", "findings", "--state", "fixed"]));
    let fixed = &fixed["findings"][0];
    assert_eq!(fixed["fixed_in"], "3911d59");
    assert_eq!(fixed["commit"], "fdb8bf3", "the review's, as it names none");
    assert_eq!(
        fixed["places"][1]["quoted"],
        "/// `strict` counts Violations"
    );
    let open = data(&repo.run(&["--json", "findings"]));
    assert_eq!(open["findings"][0]["suggestion"], "say it needs them");
    assert_eq!(open["findings"][0]["added_by"], "jace");
    let ended = json!(1_797_981_600_000_i64);
    assert_eq!((&fixed["added_ms"], &fixed["settled_ms"]), (&ended, &ended));

    let again = data(&repo.send(REVIEW));
    assert_eq!(
        (&again["held"], &again["unchanged"]),
        (&json!(true), &json!(3))
    );
    assert_eq!(again["batch"], Value::Null);

    let batch = imported["batch"].as_str().unwrap();
    ok(repo.run(&["undo", batch]));
    assert_eq!(repo.held(), []);
    // Undone, so the same review may be sent again.
    assert_eq!(data(&repo.send(REVIEW))["added"], 3);
    assert_eq!(data(&repo.send(REVIEW))["held"], true);
    assert_eq!(repo.held().len(), 3);
}

#[test]
fn a_later_review_changes_only_what_it_may() {
    // What each review says, in turn, and the state the Finding is left in.
    for (first, then, left, outcome) in [
        ("open", "open", "open", "unchanged"),
        ("fixed", "open", "open", "reopened"),
        ("accepted", "open", "accepted", "unchanged"),
        ("open", "fixed", "fixed", "settled"),
        ("rebutted", "fixed", "fixed", "settled"),
        ("deferred", "rebutted", "deferred", "unchanged"),
        ("fixed", "accepted", "accepted", "settled"),
    ] {
        let repo = Repo::new();
        data(&repo.send(&saying("a", first)));
        let later = data(&repo.send(&saying("b", then)));
        assert_eq!(later[outcome], 1, "{first} then {then}: {later}");
        let held = repo.held();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].1, left, "{first} then {then}");
    }
}

#[test]
fn an_answer_given_in_tm_stands_when_a_review_is_sent_again() {
    // What each review says of the Finding `first` added, and what is done
    // in tm before it is sent again: one that added it, one that changed
    // nothing and one that settled it.
    for (first, sent, verb, left) in [
        (None, "open", "fix", "fixed"),
        (Some("open"), "open", "fix", "fixed"),
        (Some("open"), "fixed", "reopen", "open"),
    ] {
        let repo = Repo::new();
        if let Some(first) = first {
            data(&repo.send(&saying("first", first)));
        }
        data(&repo.send(&saying("a", sent)));
        repo.settle(verb);
        let again = data(&repo.send(&saying("a", sent)));
        assert_eq!(
            (&again["held"], &again["unchanged"]),
            (&json!(true), &json!(1))
        );
        assert_eq!(repo.only()["state"], left, "{first:?}, {sent}, {verb}");
    }
}

#[test]
fn a_restored_export_still_knows_the_reviews_it_holds() {
    let repo = Repo::new();
    data(&repo.send(&saying("kept", "open")));
    let undone = data(&repo.send(&saying("undone", "fixed")));
    ok(repo.run(&["undo", undone["batch"].as_str().unwrap()]));
    repo.settle("fix");
    let file = repo.scratch.0.join("export.jsonl");
    fs::write(&file, ok(repo.run(&["export"])).stdout).unwrap();
    fs::remove_dir_all(workspace_dir(&repo.scratch, &repo.dir)).unwrap();
    ok(repo.run(&["import", file.to_str().unwrap()]));

    assert_eq!(data(&repo.send(&saying("kept", "open")))["held"], true);
    assert_eq!(repo.only()["state"], "fixed");
    assert_eq!(data(&repo.send(&saying("undone", "fixed")))["held"], false);
}

#[test]
fn a_finding_undone_with_the_review_that_added_it_comes_back_under_a_new_id() {
    let repo = Repo::new();
    let first = data(&repo.send(&saying("a", "open")));
    data(&repo.send(&saying("b", "open")));
    ok(repo.run(&["undo", first["batch"].as_str().unwrap()]));
    let again = repo.send(&saying("b", "open"));
    assert_eq!(doc(&again)["warnings"], json!([NOT_HELD]));
    assert_eq!(repo.held(), []);
    assert_eq!(data(&repo.send(&saying("b2", "open")))["added"], 1);
    repo.only();
}

#[test]
fn an_import_undone_and_sent_again_is_not_brought_back_twice() {
    let repo = Repo::new();
    let first = data(&repo.send(&saying("a", "open")));
    let undo = data(&repo.run(&["--json", "undo", first["batch"].as_str().unwrap()]));
    data(&repo.send(&saying("a", "open")));
    let back = repo.run(&["--json", "undo", undo["batch"].as_str().unwrap()]);
    assert_eq!(doc(&back)["error"], "undo_conflict", "{back:?}");
    repo.only();
}

#[test]
fn eight_senders_of_one_review_add_it_once() {
    let repo = Repo::new();
    let send = |n: usize| {
        // The last two are another review, saying the same.
        let id = if n < 6 { "a" } else { "b" };
        data(&repo.send(&saying(id, "open")))["added"]
            .as_u64()
            .unwrap()
    };
    let added: u64 = std::thread::scope(|scope| {
        let senders: Vec<_> = (0..8).map(|n| scope.spawn(move || send(n))).collect();
        senders
            .into_iter()
            .map(|sender| sender.join().unwrap())
            .sum()
    });
    assert_eq!(added, 1);
    repo.only();
}

#[test]
fn each_project_keeps_its_own_reviews_and_findings() {
    let repo = Repo::new();
    let map = repo.dir.join(".config/tm.toml");
    let jace = Actor::human("jace");
    let file = RepoFile::parse(&fs::read_to_string(&map).unwrap()).unwrap();
    let at = Workspace::at(&repo.scratch.home(), file.workspace).store_path();
    let mut store = Store::open(&at).unwrap();
    let (other, _) = store.create_project(&jace, "TUI", "Terminal UI").unwrap();
    store.create_issue(&jace, other, "task", "x").unwrap();
    drop(store);
    let mapped = fs::read_to_string(&map).unwrap();
    fs::write(
        &map,
        format!("{mapped}\n[[paths]]\nprefix = \"tui\"\nproject = \"TUI\"\n"),
    )
    .unwrap();
    let tui = repo.dir.join("tui");
    fs::create_dir(&tui).unwrap();

    data(&repo.send(&saying("pr-9", "open")));
    let args = ["--json", "import", "--findings", "-"];
    let there = tm_piped(&repo.scratch, &tui, &args, saying("pr-9", "open"));
    assert_eq!(data(&there)["added"], 1, "the same id, another Project");

    // New, and then of a Finding already held.
    for text in ["new", "it leaks"] {
        let review = format!(
            "{}{}\n",
            saying("cross", "open"),
            json!({"_type": "finding", "text": text, "places": [{"path": "a.rs"}], "issue": "TUI-1"})
        );
        let refused = doc(&repo.send(&review));
        assert_eq!(refused["error"], "invalid_export", "{refused}");
        assert_eq!(refused["line"], 3, "{refused}");
    }
}

#[test]
fn every_field_a_finding_gives_is_kept() {
    let repo = Repo::new();
    let issues = data(&repo.run(&["--json", "list"]));
    let ids = issues["issues"].as_array().unwrap();
    let two = ids.iter().find(|issue| issue["key"] == "TM-2").unwrap()["id"].clone();
    let review =
        json!({"_type": "review", "id": "é".repeat(200), "issue": "TM-1", "commit": "aaa"});
    let finding = json!({
        "_type": "finding", "text": "  padded\n", "places": [{"path": "a.rs"}], "issue": two,
        "commit": "bbb", "severity": "critical", "class": "leak", "suggestion": "close it",
        "reviewers": ["codex", "claude"], "state": "deferred", "deferred_to": "TM-1"
    });
    data(&repo.send(&format!("{review}\n{finding}\n")));
    let held = repo.only();
    for (field, value) in [
        ("text", json!("padded")),
        ("commit", json!("bbb")),
        ("severity", json!("critical")),
        ("class", json!("leak")),
        ("suggestion", json!("close it")),
        ("reviewers", json!(["codex", "claude"])),
        ("state", json!("deferred")),
    ] {
        assert_eq!(held[field], value, "{field}");
    }
    assert_eq!(held["issue"]["key"], "TM-2");
    assert_eq!(held["deferred_to"]["key"], "TM-1");
    for state in ["accepted", "rebutted"] {
        let repo = Repo::new();
        data(&repo.send(&saying("a", state)));
        let held = repo.only();
        assert_eq!(
            (&held["state"], &held["reason"]),
            (&json!(state), &json!("why"))
        );
    }
}

#[test]
fn an_import_says_what_it_did_in_words() {
    let repo = Repo::new();
    let say = |args: &[&str], review: &str| {
        let args = [&["import", "--findings", "-"], args].concat();
        text(&ok(tm_piped(&repo.scratch, &repo.dir, &args, review)).stdout)
    };
    assert_eq!(
        say(&["--dry-run"], REVIEW),
        "would import review review:1: 3 added\n"
    );
    let imported = say(&[], REVIEW);
    assert!(
        imported.starts_with("imported review review:1: 3 added\nundo this with: tm undo "),
        "{imported}"
    );
    assert_eq!(
        say(&[], REVIEW),
        "review review:1 was imported before; nothing was written\n"
    );
    let empty = "{\"_type\":\"review\",\"id\":\"clean\"}\n";
    assert!(say(&[], empty).starts_with("imported review clean: no Findings\n"));
    for other in [&["--records"][..], &["--from", "beads"]] {
        let args = [&["import", "--findings", "-"], other].concat();
        let refused = repo.run(&args);
        assert_eq!(refused.status.code(), Some(2), "{other:?}: {refused:?}");
    }
}

#[test]
fn a_changed_review_under_the_same_id_says_what_it_lacks() {
    let repo = Repo::new();
    data(&repo.send(&saying("a", "open")));
    let more = format!(
        "{}{}\n",
        saying("a", "open"),
        r#"{"_type":"finding","text":"new","places":[{"path":"b.rs"}]}"#
    );
    let sent = repo.send(&more);
    assert_eq!(data(&sent)["findings"][1]["finding"], Value::Null);
    assert_eq!(doc(&sent)["warnings"], json!([NOT_HELD]));
    assert_eq!(repo.held().len(), 1);
}

#[test]
fn a_file_naming_one_finding_twice_meets_its_own_first_mention() {
    for (states, outcomes, left) in [
        (&["open", "fixed"][..], &["added", "settled"][..], "fixed"),
        (&["fixed", "open"], &["added", "reopened"], "open"),
        (
            &["open", "fixed", "open"],
            &["added", "settled", "reopened"],
            "open",
        ),
        (
            &["accepted", "open", "rebutted"],
            &["added", "unchanged", "unchanged"],
            "accepted",
        ),
    ] {
        let repo = Repo::new();
        let mut review = saying("a", states[0]);
        for state in &states[1..] {
            review += saying("a", state).lines().nth(1).unwrap();
            review.push('\n');
        }
        let args = ["--json", "import", "--findings", "-", "--dry-run"];
        let dry = data(&tm_piped(&repo.scratch, &repo.dir, &args, &review));
        let ids: Vec<&Value> = (dry["findings"].as_array().unwrap().iter())
            .map(|finding| &finding["finding"])
            .collect();
        assert_eq!(
            ids,
            vec![&Value::Null; states.len()],
            "none is in the store"
        );
        let sent = data(&repo.send(&review));
        let said: Vec<&str> = (sent["findings"].as_array().unwrap().iter())
            .map(|finding| finding["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(said, outcomes, "{states:?}");
        assert_eq!(repo.only()["state"], left, "{states:?}");
    }
}

#[test]
fn a_line_that_is_wrong_refuses_the_whole_file_and_is_named() {
    let repo = Repo::new();
    let review = r#"{"_type":"review","id":"a"}"#;
    let good = r#"{"_type":"finding","text":"x","places":[{"path":"a.rs"}]}"#;
    let with = |fields: &str| {
        format!(r#"{{"_type":"finding","text":"y","places":[{{"path":"b.rs"}}],{fields}}}"#)
    };
    for (line, reason) in [
        ("{".to_owned(), "the line ends early"),
        (review.to_owned(), "a second review"),
        (r#"{"_type":"issue"}"#.to_owned(), "is not finding"),
        (r#"{"text":"y"}"#.to_owned(), "has no _type"),
        (
            with(r#""sevrity":"high""#),
            "not a review record: unknown field `sevrity`",
        ),
        (with(r#""severity":"huge""#), "unknown variant `huge`"),
        (with(r#""state":"parked""#), "is not one of open, fixed"),
        (with(r#""state":"accepted""#), "accepted needs reason"),
        (
            with(r#""state":"rebutted","reason":" ""#),
            "reason is blank",
        ),
        (with(r#""reason":"why""#), "open takes no reason"),
        (with(r#""deferred_to":"TM-1""#), "open takes no deferred_to"),
        (with(r#""state":"rebutted""#), "rebutted needs reason"),
        (with(r#""state":"deferred""#), "deferred needs deferred_to"),
        (
            with(r#""issue":"0190a000-0000-7000-8000-000000000009""#),
            "no Issue is 0190a000",
        ),
        (
            with(r#""state":"deferred","fixed_in":"x""#),
            "deferred takes no fixed_in",
        ),
        (
            with(r#""state":"deferred","deferred_to":"TM-9""#),
            "no Issue is TM-9",
        ),
        (with(r#""issue":"nope""#), "no Issue is nope"),
        (with(r#""issue":"a\u001bb""#), "no Issue is a\\u{1b}b"),
        (good.replace("a.rs", "../a.rs"), "path"),
    ] {
        let refused = repo.send(&format!("{review}\n{good}\n{line}\n"));
        assert_eq!(refused.status.code(), Some(1), "{line}: {refused:?}");
        let refused = doc(&refused);
        assert_eq!(refused["error"], "invalid_export", "{line}: {refused}");
        assert_eq!(refused["line"], 3, "{line}: {refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains(reason), "{line}: {message}");
        let unknown = reason.starts_with("no Issue is ");
        assert_eq!(refused["reference"] != Value::Null, unknown, "{refused}");
        if let Some(named) = refused["reference"].as_str() {
            let shown = named.replace('\u{1b}', "\\u{1b}");
            assert!(
                message.ends_with(&format!("no Issue is {shown}")),
                "{message}"
            );
        }
    }
    let id = |id: &str| json!({"_type": "review", "id": id}).to_string();
    for (file, line, reason) in [
        (String::new(), 0, "the file is empty"),
        (good.to_owned(), 1, "the first line is not a review"),
        (id(" "), 1, "id is blank"),
        (id(" a"), 1, "space around it"),
        (id("a\u{7}b"), 1, "a control character"),
        (
            id(&"é".repeat(201)),
            1,
            "is 201 characters; the limit is 200",
        ),
        (
            review.replace('}', r#","at":"noon"}"#),
            1,
            "at \"noon\" is not an RFC 3339 time",
        ),
        (
            review.replace('}', r#","at":"1960-01-01T00:00:00Z"}"#),
            1,
            "is outside the supported range",
        ),
        (
            review.replace('}', r#","issue":"TM-9"}"#),
            1,
            "no Issue is TM-9",
        ),
        (
            review.replace('}', r#","comit":"x"}"#),
            1,
            "unknown field `comit`",
        ),
    ] {
        let refused = repo.send(&file);
        assert_eq!(refused.status.code(), Some(1), "{file}: {refused:?}");
        let refused = doc(&refused);
        assert_eq!(refused["line"], line, "{file}: {refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains(reason), "{file}: {message}");
    }
    assert_eq!(repo.held(), []);
}
