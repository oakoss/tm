//! `tm finding` and `tm findings`, and an Issue's Findings on `tm show`
//! (ADR 0024).

use std::fs;

use serde_json::{Value, json};

use tm_core::Actor;

use crate::support::{Scratch, data, doc, initialized, ok, text, tm, tm_piped};

/// A repo with Issue TM-1 and a source file, and a way to run tm in it.
fn repo(scratch: &Scratch) -> impl Fn(&[&str]) -> std::process::Output + '_ {
    let (repo, store, _) = initialized(scratch);
    drop(store);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/a.rs"), "one\ntwo\nthree\n").unwrap();
    ok(tm(
        scratch,
        &repo,
        &["create", "--type", "task", "--title", "reviewed"],
    ));
    move |args| tm(scratch, &repo, args)
}

fn short(finding: &Value) -> String {
    let id = finding["id"].as_str().unwrap().replace('-', "");
    id[id.len() - 12..].to_owned()
}

#[test]
fn a_finding_is_added_listed_shown_and_settled() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    ok(run(&[
        "finding",
        "add",
        "reads it twice",
        "--at",
        "src/a.rs",
    ]));
    let added = data(&run(&[
        "--json",
        "finding",
        "add",
        "names it wrong",
        "--at",
        "src/a.rs:2-3",
        "--quote",
        "--issue",
        "TM-1",
        "--severity",
        "high",
        "--reviewer",
        "codex",
    ]));
    let finding = &added["finding"];
    assert_eq!(
        finding["places"],
        json!([{ "path": "src/a.rs", "lines": { "first": 2, "last": 3 }, "quoted": "two\nthree" }])
    );
    assert_eq!(finding["issue"]["key"], "TM-1");
    let id = short(finding);

    let listed = text(&run(&["findings", "--issue", "TM-1"]).stdout);
    assert_eq!(
        listed,
        format!("{id}  high  src/a.rs:2-3  names it wrong  (TM-1)\n")
    );
    let shown = text(&run(&["finding", "show", &id]).stdout);
    assert!(
        shown.starts_with(&format!(
            "Finding {id}  open\n  names it wrong\nat src/a.rs:2-3\n  | two\n  | three\nissue: TM-1\n"
        )),
        "{shown}"
    );

    let settled = text(&run(&["finding", "accept", &id, "the name is public"]).stdout);
    assert!(
        settled.starts_with(&format!(
            "Finding {id} is accepted: the name is public\nundo this with: tm undo "
        )),
        "{settled}"
    );
    let again = text(&run(&["finding", "accept", &id, "the name is public"]).stdout);
    assert_eq!(
        again,
        format!("Finding {id} is already accepted: the name is public\n")
    );
    assert_eq!(
        text(&run(&["findings", "--issue", "TM-1"]).stdout),
        "no Findings match, of 1; --state all includes the settled ones\n"
    );
    // Its reason is searched too.
    let found = data(&run(&["--json", "findings", "--state", "all", "PUBLIC"]));
    assert_eq!(found["findings"][0]["reason"], "the name is public");
    assert_eq!(found["findings"].as_array().unwrap().len(), 1);

    ok(run(&["undo"]));
    let reopened = data(&run(&["--json", "finding", "show", &id]));
    assert_eq!(reopened["finding"]["state"], "open");
}

#[test]
fn an_issue_shows_its_open_findings_and_counts_the_settled() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    let add = |what: &str| {
        let added = data(&run(&[
            "--json", "finding", "add", what, "--at", "src/a.rs", "--issue", "TM-1",
        ]));
        short(&added["finding"])
    };
    assert!(!text(&run(&["show", "TM-1"]).stdout).contains("Findings"));
    let (fixed, open) = (add("first"), add("second"));
    ok(run(&["finding", "fix", &fixed, "--commit", "abc1234"]));
    let shown = text(&run(&["show", "TM-1"]).stdout);
    assert!(
        shown.contains(&format!(
            "Findings (1 open, 1 fixed):\n  {open}  -  src/a.rs  second  (TM-1)\n"
        )),
        "{shown}"
    );
    assert!(!shown.contains("first"), "{shown}");
    let again = text(&run(&["finding", "fix", &fixed]).stdout);
    assert_eq!(
        again,
        format!("Finding {fixed} is already fixed in abc1234\n")
    );
    let json = data(&run(&["--json", "show", "TM-1"]));
    assert_eq!(json["findings"].as_array().unwrap().len(), 2);
    assert_eq!(json["findings"][1]["fixed_in"], "abc1234");
}

#[test]
fn deferring_creates_an_issue_derived_from_the_one_reviewed() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    let added = data(&run(&[
        "--json",
        "finding",
        "add",
        "needs a rewrite",
        "--at",
        "src/a.rs:1",
        "--issue",
        "TM-1",
    ]));
    let id = short(&added["finding"]);
    let said = text(&run(&["finding", "defer", &id, "--type", "task"]).stdout);
    assert!(
        said.starts_with(&format!("Finding {id} is deferred to TM-2\n")),
        "{said}"
    );
    let made = text(&run(&["show", "TM-2"]).stdout);
    assert!(made.starts_with("TM-2  needs a rewrite\n"), "{made}");
    assert!(made.contains("At src/a.rs:1"), "{made}");
    assert!(made.contains("is derived from TM-1"), "{made}");

    let twice = run(&["--json", "finding", "defer", &id, "--type", "task"]);
    let refused = doc(&twice);
    assert_eq!(refused["field"], "state", "{twice:?}");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("already deferred to TM-2"), "{message}");
    assert_eq!(doc(&run(&["--json", "show", "TM-3"]))["error"], "not_found");

    // One undo takes back the Issue and the deferral together.
    ok(run(&["undo"]));
    let held = data(&run(&["--json", "finding", "show", &id]));
    assert_eq!(held["finding"]["state"], "open");
    let issue = data(&run(&["--json", "show", "TM-2"]));
    assert_eq!(issue["fields"]["archived"], true, "{issue}");

    ok(run(&["finding", "defer", &id, "--issue", "TM-1"]));
    let listed = text(&run(&["findings", "--state", "deferred"]).stdout);
    assert!(listed.ends_with("(TM-1, deferred to TM-1)\n"), "{listed}");
    let neither = run(&["finding", "defer", &id]);
    assert_eq!(neither.status.code(), Some(2), "{neither:?}");
}

#[test]
fn adding_a_held_finding_names_what_it_did_not_keep() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    let add = |extra: &[&str]| {
        let mut args = vec!["--json", "finding", "add", "reads it twice", "--at"];
        args.extend(extra);
        data(&run(&args))
    };
    let first = [
        "src/a.rs:2",
        "--quote",
        "--severity",
        "low",
        "--reviewer",
        "codex",
        "--commit",
        "def4567890",
    ];
    let made = add(&first);
    assert_eq!(made["not_kept"], json!([]));
    let id = short(&made["finding"]);
    assert_eq!(add(&first)["not_kept"], json!([]), "nothing new was said");
    for less in [&["src/a.rs"][..], &["src/a.rs", "--commit", "def4567"]] {
        assert_eq!(add(less)["not_kept"], json!([]), "{less:?} says less");
    }

    let more = [
        "finding",
        "add",
        "reads it twice",
        "--at",
        "src/a.rs:3",
        "--at",
        "src/b.rs",
        "--issue",
        "TM-1",
        "--commit",
        "abc123",
        "--class",
        "waste",
        "--severity",
        "high",
        "--suggestion",
        "read it once",
        "--reviewer",
        "codex",
        "--reviewer",
        "claude",
        "--reviewer",
        "claude",
    ];
    let lost = "  not kept, as only its state can change: place src/a.rs:3, place src/b.rs, Issue TM-1, commit abc123, class waste, severity high, the suggested fix, reviewer claude\n";
    assert_eq!(
        text(&run(&more).stdout),
        format!("Finding {id} already says that, and is open\n{lost}")
    );
    ok(run(&["finding", "fix", &id]));
    let again = text(&run(&more).stdout);
    assert!(
        again.starts_with(&format!("Finding {id} is open again\n{lost}")),
        "{again}"
    );
    assert_eq!(
        add(&more[4..])["not_kept"],
        json!([
            "places",
            "issue",
            "commit",
            "class",
            "severity",
            "suggestion",
            "reviewers"
        ])
    );

    // The lines are the same, but what they hold has changed since.
    fs::write(scratch.0.join("repo/src/a.rs"), "one\nTWO\nthree\n").unwrap();
    let quoted = [
        "finding",
        "add",
        "reads it twice",
        "--at",
        "src/a.rs:2",
        "--quote",
    ];
    let said = text(&run(&quoted).stdout);
    assert!(said.ends_with(": the text of src/a.rs:2\n"), "{said}");
}

/// A review can name one place twice, quoting it only once.
#[test]
fn a_quote_held_at_either_of_two_like_places_is_kept() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    let review = concat!(
        r#"{"_type":"review","id":"r"}"#,
        "\n",
        r#"{"_type":"finding","text":"q","places":[{"path":"src/a.rs","lines":{"first":2,"last":2}},{"path":"src/a.rs","lines":{"first":2,"last":2},"quoted":"two"}]}"#,
    );
    let args = ["import", "--findings", "-"];
    ok(tm_piped(&scratch, &scratch.0.join("repo"), &args, review));
    let args = [
        "--json",
        "finding",
        "add",
        "q",
        "--at",
        "src/a.rs:2",
        "--quote",
    ];
    assert_eq!(data(&run(&args))["not_kept"], json!([]));
}

#[test]
fn the_same_finding_is_not_added_twice_and_a_fixed_one_opens_again() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    let add = || run(&["finding", "add", "reads it  twice", "--at", "src/a.rs"]);
    ok(add());
    let listed = data(&run(&["--json", "findings"]));
    let id = short(&listed["findings"][0]);
    assert_eq!(
        text(&add().stdout),
        format!("Finding {id} already says that, and is open\n")
    );
    ok(run(&["finding", "fix", &id]));
    let back = text(&add().stdout);
    assert!(
        back.starts_with(&format!("Finding {id} is open again\n")),
        "{back}"
    );
    ok(run(&["finding", "rebut", &id, "it reads once"]));
    assert_eq!(
        text(&add().stdout),
        format!("Finding {id} already says that, and is rebutted: it reads once\n")
    );
    let blank = run(&["--json", "finding", "accept", &id, " "]);
    assert_eq!(doc(&blank)["field"], "reason", "{blank:?}");
    assert_eq!(
        data(&run(&["--json", "findings", "--state", "all"]))["total"],
        1
    );
}

#[test]
fn quoting_needs_lines_the_file_has() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    for place in ["src/a.rs", "src/a.rs:3-4", "src/none.rs:1"] {
        let refused = run(&["--json", "finding", "add", "x", "--at", place, "--quote"]);
        assert_eq!(refused.status.code(), Some(1), "{place}: {refused:?}");
        assert_eq!(doc(&refused)["field"], "quoted", "{place}");
    }
    let listed = text(&run(&["findings", "--state", "all"]).stdout);
    assert_eq!(listed, "no Findings in this Project\n");
}

#[test]
fn each_filter_narrows_the_list_and_every_word_must_match() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    ok(run(&[
        "finding",
        "add",
        "reads twice",
        "--at",
        "src/a.rs:1",
        "--at",
        "docs/b.md",
        "--severity",
        "high",
        "--class",
        "waste",
        "--reviewer",
        "codex",
    ]));
    ok(run(&[
        "finding",
        "add",
        "names it wrong",
        "--at",
        "lib/c.rs",
        "--severity",
        "low",
    ]));
    let listed = |args: &[&str]| {
        let found = data(&run(&[&["--json", "findings"], args].concat()));
        let found = found["findings"].as_array().unwrap().clone();
        let texts = found
            .iter()
            .map(|held| held["text"].as_str().unwrap().to_owned());
        texts.collect::<Vec<_>>()
    };
    let both = ["names it wrong", "reads twice"];
    assert_eq!(listed(&[]), both, "the newest first");
    for only in [
        &["--path", "src"][..],
        &["--path", "docs/b.md"],
        &["--severity", "high"],
        &["waste"],
        &["codex"],
        &["docs/b.md"],
        &["reads", "TWICE"],
    ] {
        assert_eq!(listed(only), ["reads twice"], "{only:?}");
    }
    for none in [
        &["reads", "wrong"][..],
        &["--path", "sr"],
        &["--severity", "medium"],
    ] {
        assert_eq!(listed(none), Vec::<String>::new(), "{none:?}");
    }
    let text = text(&run(&["findings", "--severity", "high"]).stdout);
    assert!(
        text.ends_with("  high  src/a.rs:1 +1  reads twice\n"),
        "{text}"
    );
}

#[test]
fn an_add_keeps_everything_given_and_reads_its_text_from_stdin() {
    let scratch = Scratch::new();
    let (at, store, _) = initialized(&scratch);
    drop(store);
    let args = [
        "--json",
        "finding",
        "add",
        "-",
        "--at",
        "a.rs",
        "--commit",
        "abc1234",
        "--class",
        "waste",
        "--suggestion",
        "read once",
        "--severity",
        "medium",
        "--reviewer",
        "codex",
        "--reviewer",
        "claude",
    ];
    let added = data(&tm_piped(&scratch, &at, &args, "  first line\nsecond\n\n"));
    let held = &added["finding"];
    assert_eq!(held["text"], "first line\nsecond");
    for (field, value) in [
        ("commit", json!("abc1234")),
        ("class", json!("waste")),
        ("suggestion", json!("read once")),
        ("severity", json!("medium")),
        ("reviewers", json!(["codex", "claude"])),
        ("settled_by", Value::Null),
    ] {
        assert_eq!(held[field], value, "{field}");
    }
    let shown = text(&tm(&scratch, &at, &["finding", "show", &short(held)]).stdout);
    assert!(
        shown.ends_with(
            "at a.rs\nseverity: medium\nclass: waste\nsuggested fix: read once\ncommit: abc1234\nraised by: codex, claude\nadded by: jace\n"
        ),
        "{shown}"
    );
}

#[test]
fn a_deferral_titles_the_issue_and_says_how_to_fix_it() {
    let scratch = Scratch::new();
    let run = repo(&scratch);
    let long = format!("{}\nmore", "x".repeat(100));
    let add = |what: &str| {
        let added = data(&run(&[
            "--json",
            "finding",
            "add",
            what,
            "--at",
            "src/a.rs",
            "--suggestion",
            "read once",
        ]));
        short(&added["finding"])
    };
    let (cut, named) = (add(&long), add("another"));
    let deferred = data(&run(&[
        "--json", "finding", "defer", &cut, "--type", "task",
    ]));
    assert_eq!(deferred["finding"]["deferred_to"]["key"], "TM-2");
    let made = data(&run(&["--json", "show", "TM-2"]));
    let title = made["fields"]["title"].as_str().unwrap();
    assert!(title.starts_with("xxx") && title.len() <= 83, "{title}");
    assert!(!title.contains("more"), "{title}");
    let description = made["fields"]["description"].as_str().unwrap();
    assert!(
        description.ends_with("Suggested fix: read once"),
        "{description}"
    );
    ok(run(&[
        "finding", "defer", &named, "--type", "task", "--title", "Mine",
    ]));
    assert_eq!(
        data(&run(&["--json", "show", "TM-3"]))["fields"]["title"],
        "Mine"
    );
}

#[test]
fn a_finding_stays_in_its_project_and_an_undone_one_leaves_its_issue() {
    let scratch = Scratch::new();
    let (at, mut store, _) = initialized(&scratch);
    let jace = Actor::human("jace");
    let (other, _) = store.create_project(&jace, "TUI", "Terminal UI").unwrap();
    store
        .create_issue(&jace, other, "task", "elsewhere")
        .unwrap();
    drop(store);
    let mapped = fs::read_to_string(at.join(".config/tm.toml")).unwrap();
    let both = format!("{mapped}\n[[paths]]\nprefix = \"tui\"\nproject = \"TUI\"\n");
    fs::write(at.join(".config/tm.toml"), both).unwrap();
    fs::create_dir_all(at.join("tui")).unwrap();
    fs::write(at.join("a.rs"), "one\n").unwrap();
    let tui = at.join("tui");

    let crossing = [
        "--json", "finding", "add", "x", "--at", "a.rs", "--issue", "TUI-1",
    ];
    let refused = tm(&scratch, &at, &crossing);
    assert_eq!(doc(&refused)["field"], "issue", "{refused:?}");
    // Holding the same Finding does not let the Issue pass.
    ok(tm(&scratch, &at, &["finding", "add", "x", "--at", "a.rs"]));
    let refused = tm(&scratch, &at, &crossing);
    assert_eq!(doc(&refused)["field"], "issue", "{refused:?}");
    // From a directory below the root, a place still counts from the root.
    let args = [&crossing[..], &["--at", "a.rs:1", "--quote"]].concat();
    let unlined = tm(&scratch, &tui, &args);
    assert_eq!(doc(&unlined)["field"], "quoted", "{unlined:?}");
    let args = [
        "--json", "finding", "add", "x", "--at", "a.rs:1", "--quote", "--issue", "TUI-1",
    ];
    let added = data(&tm(&scratch, &tui, &args));
    assert_eq!(added["finding"]["places"][0]["quoted"], "one");

    let id = short(&added["finding"]);
    // tm show prints it from the repo's other Project, so it is settled there
    // too; a repo that does not map its Project cannot name it.
    ok(tm(&scratch, &at, &["finding", "fix", &id]));
    let listed = text(
        &tm(
            &scratch,
            &at,
            &["findings", "--issue", "TUI-1", "--state", "all"],
        )
        .stdout,
    );
    assert!(listed.starts_with(&id), "{listed}");
    ok(tm(&scratch, &at, &["finding", "reopen", &id]));
    let map = at.join(".config/tm.toml");
    let both = fs::read_to_string(&map).unwrap();
    fs::write(&map, mapped).unwrap();
    let outside = tm(&scratch, &at, &["--json", "finding", "fix", &id]);
    assert_eq!(outside.status.code(), Some(1), "{outside:?}");
    fs::write(&map, both).unwrap();
    assert!(text(&tm(&scratch, &tui, &["show", "TUI-1"]).stdout).contains("Findings (1 open)"));
    ok(tm(
        &scratch,
        &tui,
        &["undo", added["batch"].as_str().unwrap()],
    ));
    assert!(!text(&tm(&scratch, &tui, &["show", "TUI-1"]).stdout).contains("Findings"));
}
