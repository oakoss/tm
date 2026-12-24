use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use tm_core::{Actor, Change, ProjectId};
use tm_store::{Draft, Store};
use uuid::Uuid;

use crate::support::{Scratch, initialized, set, text, tm, tm_command, unpassed};

fn new(store: &mut Store, project: ProjectId, title: &str) -> Uuid {
    store
        .create_issue(&Actor::human("jace"), project, "task", title)
        .unwrap()
        .0
}

fn list(scratch: &Scratch, repo: &Path, args: &[&str]) -> (bool, Value) {
    let out = tm(scratch, repo, &[&["list", "--json"], args].concat());
    assert_eq!(text(&out.stderr), "", "nothing reaches stderr in JSON mode");
    (
        out.status.success(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

fn keys(doc: &Value) -> Vec<String> {
    let mut keys: Vec<String> = doc["data"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
}

#[test]
fn json_list_and_ready_carry_the_stores_warnings() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    new(&mut store, project, "t");
    store
        .connection()
        .execute(
            "INSERT INTO unapplied (op_id, reason) VALUES (?1, ?2)",
            (Uuid::now_v7().as_bytes().to_vec(), "unknown field"),
        )
        .unwrap();
    for command in ["list", "ready"] {
        let out = tm(&scratch, &repo, &["--json", command]);
        assert!(out.status.success(), "{command}: {out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            doc["warnings"],
            json!(["1 logged operation did not apply in full; tm doctor will list it"]),
            "{command}"
        );
    }
}

#[test]
fn with_no_filter_list_shows_the_open_work() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    new(&mut store, project, "todo");
    for (title, status) in [
        ("triage", "triage"),
        ("active", "in_progress"),
        ("done", "done"),
        ("cancelled", "cancelled"),
    ] {
        let issue = new(&mut store, project, title);
        set(&mut store, project, issue, "status", json!(status));
    }
    let archived = new(&mut store, project, "archived");
    set(&mut store, project, archived, "status", json!("done"));
    unpassed(
        store
            .append(Draft {
                actor: Actor::human("jace"),
                project,
                subject: archived,
                change: Change::SetField {
                    field: "archived".into(),
                    label: String::new(),
                    value: json!(true),
                    value_label: None,
                },
            })
            .unwrap(),
    );

    let (ok, doc) = list(&scratch, &repo, &[]);
    assert!(ok, "{doc}");
    assert_eq!(keys(&doc), ["TM-1", "TM-2", "TM-3"]);
    assert_eq!(doc["data"]["total"], 3);
    let first = &doc["data"]["issues"][0];
    assert_eq!(first["project"], "TM");
    assert!(first["fields"]["title"].is_string(), "{first}");

    let (_, doc) = list(&scratch, &repo, &["category:done,cancelled"]);
    assert_eq!(keys(&doc), ["TM-4", "TM-5"]);
    let (_, doc) = list(&scratch, &repo, &["status:done"]);
    assert_eq!(keys(&doc), ["TM-4"]);
    let (_, doc) = list(&scratch, &repo, &["-Status:todo"]);
    assert_eq!(keys(&doc), ["TM-2", "TM-3", "TM-4", "TM-5"]);
    let (_, doc) = list(&scratch, &repo, &["archived:true"]);
    assert_eq!(keys(&doc), ["TM-6"]);
    let (_, doc) = list(&scratch, &repo, &["priority:none"]);
    assert_eq!(
        keys(&doc),
        ["TM-1", "TM-2", "TM-3"],
        "a filter naming no state narrows the open work"
    );
    let (_, doc) = list(&scratch, &repo, &["DONE"]);
    assert_eq!(
        keys(&doc),
        Vec::<String>::new(),
        "a word narrows it too: {doc}"
    );
    let (_, doc) = list(&scratch, &repo, &["text:done", "status:done"]);
    assert_eq!(keys(&doc), ["TM-4"]);
    let (_, doc) = list(&scratch, &repo, &["triage", "active"]);
    assert_eq!(keys(&doc), Vec::<String>::new(), "every word: {doc}");
    let (_, doc) = list(&scratch, &repo, &["--", "-text:todo"]);
    assert_eq!(keys(&doc), ["TM-2", "TM-3"]);

    for args in [
        &["--all"][..],
        &["--all", "sort:priority"],
        &["--all", "priority:none"],
    ] {
        let (ok, doc) = list(&scratch, &repo, args);
        assert!(ok, "{doc}");
        assert_eq!(
            keys(&doc),
            ["TM-1", "TM-2", "TM-3", "TM-4", "TM-5"],
            "every Status: {args:?}"
        );
    }
}

#[test]
fn filter_words_join_into_one_filter_and_limit_cuts_the_list() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b", "c"] {
        let issue = new(&mut store, project, title);
        set(&mut store, project, issue, "priority", json!("high"));
    }
    new(&mut store, project, "low");

    let (_, doc) = list(&scratch, &repo, &["priority:high", "status:todo"]);
    assert_eq!(keys(&doc), ["TM-1", "TM-2", "TM-3"]);
    let (_, doc) = list(&scratch, &repo, &["priority:high", "--limit", "2"]);
    assert_eq!(doc["data"]["issues"].as_array().unwrap().len(), 2);
    assert_eq!(doc["data"]["total"], 3);

    let flags = ["--priority", "high", "--status=todo", "--limit", "2"];
    let (_, by_flag) = list(&scratch, &repo, &flags);
    let (_, doc) = list(&scratch, &repo, &["priority:high status:todo", "--limit=2"]);
    assert_eq!(by_flag, doc, "a field given as a flag filters by it");

    let out = tm(&scratch, &repo, &["list", "priority:high", "--limit", "1"]);
    let shown = text(&out.stdout);
    assert!(shown.contains("  todo  high  "), "{shown}");
    assert!(shown.ends_with("(1 of 3 shown)\n"), "{shown}");
    let out = tm(&scratch, &repo, &["list", "priority:urgent"]);
    assert_eq!(text(&out.stdout), "no Issues match\n");

    let (ok, doc) = list(&scratch, &repo, &["stauts:todo"]);
    assert!(!ok);
    assert_eq!(doc["error"], "unknown_field", "{doc}");
    let (_, doc) = list(&scratch, &repo, &["sort:bogus"]);
    assert_eq!(doc["error"], "unknown_field", "{doc}");
    assert_eq!(doc["span"], json!([5, 10]), "the span is in what was typed");
    let (_, doc) = list(&scratch, &repo, &["parent:TM-9"]);
    assert_eq!(doc["error"], "not_found", "{doc}");
    assert_eq!(doc["message"], "parent: no Issue is TM-9", "{doc}");
    assert_eq!(doc["field"], "parent", "{doc}");
    assert_eq!(doc["kind"], "issue", "{doc}");
    assert_eq!(doc["span"], json!([7, 11]), "{doc}");
}

#[test]
fn at_me_is_the_human_an_agent_works_for() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let mine = new(&mut store, project, "mine");
    set(&mut store, project, mine, "assignee", json!("jace"));
    let theirs = new(&mut store, project, "theirs");
    set(&mut store, project, theirs, "assignee", json!("sam"));

    let run = |vars: &[(&str, &str)]| {
        let mut command = tm_command();
        command
            .args(["list", "--json", "assignee:@me"])
            .current_dir(&repo)
            .env("TM_HOME", scratch.home())
            .env_remove("TM_ACTOR")
            .env("GIT_CONFIG_GLOBAL", scratch.git_config())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        for (key, value) in vars {
            command.env(key, value);
        }
        let out = command.output().unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        doc
    };
    let doc = run(&[("TM_ACTOR", "jace"), ("CLAUDE_CODE_SESSION_ID", "s")]);
    assert_eq!(keys(&doc), ["TM-1"], "{doc}");

    let doc = run(&[("GIT_TRACE", "1")]);
    assert_eq!(doc["error"], "no_identity", "{doc}");
    let message = doc["message"].as_str().unwrap();
    assert!(
        message.contains("TM_ACTOR"),
        "the reason no one was found: {doc}"
    );
    assert!(!message.contains("trace:"), "git's trace stays out: {doc}");
}

#[test]
fn list_keeps_the_filters_order_negation_and_one_line_per_issue() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for (title, priority) in [("low", "low"), ("urgent", "urgent"), ("high", "high")] {
        let issue = new(&mut store, project, title);
        set(&mut store, project, issue, "priority", json!(priority));
    }
    let done = new(&mut store, project, "done");
    set(&mut store, project, done, "status", json!("done"));
    set(&mut store, project, done, "priority", json!("urgent"));
    new(&mut store, project, "two\nlines");

    let ordered = |doc: &Value| -> Vec<String> {
        doc["data"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|issue| issue["key"].as_str().unwrap().to_owned())
            .collect()
    };
    let (_, doc) = list(&scratch, &repo, &["sort:priority", "--limit", "2"]);
    assert_eq!(
        ordered(&doc),
        ["TM-2", "TM-3"],
        "open work only, sorted: {doc}"
    );
    assert_eq!(doc["data"]["total"], 4);
    let (ok, doc) = list(
        &scratch,
        &repo,
        &["--limit", "5", "--", "-priority:low,none"],
    );
    assert!(ok, "{doc}");
    assert_eq!(keys(&doc), ["TM-2", "TM-3"], "the done TM-4 is left out");
    let (ok, doc) = list(&scratch, &repo, &["-priority:low,none", "--limit", "1"]);
    assert!(ok, "a negated term needs no --: {doc}");
    assert_eq!(doc["data"]["issues"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["data"]["total"], 2);
    let (ok, doc) = list(&scratch, &repo, &["-priority:low", "--limt", "2"]);
    assert!(!ok);
    assert_eq!(
        doc["error"], "usage",
        "a mistyped flag is still clap's: {doc}"
    );

    let out = tm(&scratch, &repo, &["list", "priority:none"]);
    assert_eq!(text(&out.stdout).lines().count(), 1, "{out:?}");
    assert!(text(&out.stdout).ends_with("two\\nlines\n"), "{out:?}");
}

#[test]
fn a_filter_without_at_me_runs_no_git() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    new(&mut store, project, "t");
    let bin = scratch.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = scratch.0.join("git-ran");
    let git = bin.join("git");
    std::fs::write(
        &git,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = tm_command()
        .args(["list", "--json"])
        .current_dir(&repo)
        .env("TM_HOME", scratch.home())
        .env_remove("TM_ACTOR")
        .env("PATH", &bin)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!marker.exists(), "git ran for a filter without @me");
}

#[test]
fn a_filter_without_at_me_needs_no_identity() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    new(&mut store, project, "t");
    let out = tm_command()
        .args(["list", "--json"])
        .current_dir(&repo)
        .env("TM_HOME", scratch.home())
        .env_remove("TM_ACTOR")
        .env("GIT_CONFIG_GLOBAL", scratch.git_config())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(keys(&doc), ["TM-1"]);
}

#[test]
fn each_listed_issue_names_its_open_blockers() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let first = new(&mut store, project, "first");
    let second = new(&mut store, project, "second");
    let held = new(&mut store, project, "held");
    let finished = new(&mut store, project, "finished");
    let free = new(&mut store, project, "free");
    set(&mut store, project, finished, "status", json!("done"));
    let jace = Actor::human("jace");
    for (from, to) in [(first, held), (second, held), (finished, free)] {
        store.link(&jace, "blocks", from, to).unwrap();
    }

    let out = tm(&scratch, &repo, &["list", "is:blocked"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "TM-3  todo  none  held  [blocked by TM-1, TM-2]\n"
    );
    let out = tm(&scratch, &repo, &["list", "is:blocking"]);
    assert!(!text(&out.stdout).contains("blocked by"), "{out:?}");

    let (ok, doc) = list(&scratch, &repo, &["blocking:TM-3"]);
    assert!(ok, "{doc}");
    assert_eq!(keys(&doc), ["TM-1", "TM-2"]);
    let (_, doc) = list(&scratch, &repo, &[]);
    let blocked_by: Vec<(&str, &Value)> = doc["data"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| (issue["key"].as_str().unwrap(), &issue["blocked_by"]))
        .collect();
    let named = |key: &str| blocked_by.iter().find(|(k, _)| *k == key).unwrap().1;
    let blocker = |id: Uuid, key: &str| json!({ "id": id, "key": key });
    assert_eq!(
        named("TM-3"),
        &json!([blocker(first, "TM-1"), blocker(second, "TM-2")])
    );
    assert_eq!(named("TM-5"), &Value::Null, "a done blocker holds nothing");

    // A blocker a Key collision left with no Key is named by its id.
    store
        .connection()
        .execute("DELETE FROM keys WHERE issue_id = ?1", [second.as_bytes()])
        .unwrap();
    let out = tm(&scratch, &repo, &["list", "is:blocked"]);
    assert_eq!(
        text(&out.stdout),
        format!("TM-3  todo  none  held  [blocked by TM-1, {second}]\n")
    );
}

#[test]
fn tm_search_is_tm_list() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    new(&mut store, project, "Login timeout");
    new(&mut store, project, "Render glyphs");
    drop(store);
    for filter in [&["login"][..], &["login", "-type:bug"], &["-labels:x"]] {
        let searched = tm(&scratch, &repo, &[&["search"], filter].concat());
        assert!(searched.status.success(), "{filter:?}: {searched:?}");
        let listed = tm(&scratch, &repo, &[&["list"], filter].concat());
        assert_eq!(text(&searched.stdout), text(&listed.stdout), "{filter:?}");
        assert!(
            text(&searched.stdout).contains("Login timeout"),
            "{filter:?}"
        );
        assert!(
            !text(&searched.stdout).contains("Render glyphs") || filter == ["-labels:x"],
            "{filter:?}"
        );
    }
}

#[test]
fn project_takes_a_projects_key_and_names_one_that_does_not_exist() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    new(&mut store, project, "here");
    let (web, _) = store
        .create_project(&Actor::human("jace"), "WEB", "Web")
        .unwrap();
    new(&mut store, web, "there");
    drop(store);
    let (ok, doc) = list(&scratch, &repo, &["project:tm"]);
    assert!(ok, "{doc}");
    assert_eq!(keys(&doc), ["TM-1"]);

    let (ok, doc) = list(&scratch, &repo, &["project:nope"]);
    assert!(!ok);
    assert_eq!(doc["error"], "not_found", "{doc}");
    assert_eq!(doc["kind"], "project", "{doc}");
    assert_eq!(doc["value"], "nope", "{doc}");
}

#[test]
fn a_key_or_an_id_from_before_an_import_finds_its_issue() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let records = [
        json!({"_type": "issue", "source": "beads:ui-9re.5", "project": "TM", "type": "task",
               "title": "number field", "status": "done"}),
        json!({"_type": "issue", "source": "beads:ui-xvc", "project": "TM", "type": "task",
               "title": "on blur", "status": "todo", "description": "Split from ui-9re.5."}),
        json!({"_type": "issue", "source": "status:todo", "project": "TM", "type": "task",
               "title": "odd source", "status": "done"}),
    ];
    let file = scratch.0.join("records.jsonl");
    std::fs::write(&file, records.map(|record| record.to_string()).join("\n")).unwrap();
    let made = tm(
        &scratch,
        &repo,
        &["import", "--records", file.to_str().unwrap()],
    );
    assert!(made.status.success(), "{made:?}");

    let claimed = crate::support::jace(&scratch, &repo, &["claim", "TM-2", "--paths", "src"])
        .env("TM_AGENT", "claude")
        .output()
        .unwrap();
    assert!(claimed.status.success(), "{claimed:?}");
    let many = ["w"; 600].join(",") + ",ui-xvc,tm-1";

    let cases: [(&[&str], &[&str]); 21] = [
        // The Issue itself, though finished, then what mentions it.
        (&["ui-9re.5"], &["TM-1", "TM-2"]),
        (&["UI-9RE.5"], &["TM-1", "TM-2"]),
        (&["beads:ui-9re.5"], &["TM-1"]),
        (&["tm-1"], &["TM-1"]),
        (&["ui-xvc"], &["TM-2"]),
        (&["--all", "ui-9re.5"], &["TM-1", "TM-2"]),
        (&["ui-9re.5", "status:done"], &["TM-1"]),
        (&["\"beads:ui-9re.5\"", "status:done"], &["TM-1"]),
        (&["TM-1", "status:done"], &["TM-1"]),
        (&["-text:ui-xvc", "status:todo,done"], &["TM-1", "TM-3"]),
        (&["ui-9re.5", "on"], &["TM-2"]),
        (&["ui-9re"], &["TM-2"]),
        (&["TM-9"], &[]),
        (&["status:todo"], &["TM-2"]),
        (&["-text:tm-1", "status:done"], &["TM-3"]),
        (
            &[&many, "status:todo,done", "sort:title"],
            &["TM-1", "TM-2"],
        ),
        (&["--path", "src", "beads:ui-xvc"], &["TM-2"]),
        (&["--path", "docs", "ui-xvc"], &[]),
        (&["\"ui-9re.5\""], &["TM-1", "TM-2"]),
        (&["\"beads:ui-9re.5\""], &["TM-1"]),
        (&["\"status:todo\""], &["TM-3"]),
    ];
    for (args, found) in cases {
        let (ok, doc) = list(&scratch, &repo, args);
        assert!(ok, "{args:?}: {doc}");
        assert_eq!(keys(&doc), found, "{args:?}");
        assert_eq!(doc["data"]["total"], found.len(), "{args:?}");
    }
    store
        .rename_project(&Actor::human("jace"), project, Some("KERN"), None)
        .unwrap();
    for word in ["TM-1", "kern-1"] {
        let (_, doc) = list(&scratch, &repo, &[word, "status:done"]);
        assert_eq!(keys(&doc), ["TM-1"], "{word}");
    }
    let shown = tm(&scratch, &repo, &["show", "beads:ui-9re.5"]);
    assert!(
        text(&shown.stdout).starts_with("TM-1  number field"),
        "{shown:?}"
    );
}
