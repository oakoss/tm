use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};
use tm_core::scheme::{Field, FieldType, Scheme};
use tm_core::{Actor, Change};
use tm_store::{Draft, Store};

use crate::support::{Scratch, initialized, jace, ops, text, tm, tm_json, tm_piped, unpassed};

fn run(scratch: &Scratch, repo: &Path, args: &[&str]) -> (Option<i32>, Value) {
    tm_json(scratch, repo, &[&["edit"], args].concat())
}

/// `tm edit` with `input` on stdin.
fn piped(scratch: &Scratch, repo: &Path, args: &[&str], input: &str) -> Output {
    tm_piped(scratch, repo, &[&["--json", "edit"], args].concat(), input)
}

fn two_issues(scratch: &Scratch) -> (std::path::PathBuf, Store) {
    let (repo, mut store, project) = initialized(scratch);
    for title in ["parent", "child"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    (repo, store)
}

#[test]
fn an_edit_writes_fields_labels_and_parent_in_one_undoable_batch() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);

    let (code, doc) = run(
        &scratch,
        &repo,
        &[
            "TM-2",
            "--set",
            "priority=high",
            "--label",
            "cli",
            "--parent",
            "TM-1",
        ],
    );
    assert_eq!(code, Some(0), "{doc}");
    let data = &doc["data"];
    assert_eq!(data["key"], "TM-2");
    let parent_id = store.issue_by_key("TM-1").unwrap().unwrap().to_string();
    assert_eq!(
        data["changed"],
        json!([
            { "field": "priority", "before": "none", "after": "high" },
            { "field": "labels", "before": [], "after": ["cli"] },
            { "field": "parent", "before": null, "after": { "id": parent_id, "key": "TM-1" } },
        ])
    );
    let batch = data["batch"].as_str().unwrap().to_owned();

    let out = tm(&scratch, &repo, &["undo", &batch]);
    assert!(out.status.success(), "{out:?}");
    let shown: Value =
        serde_json::from_slice(&tm(&scratch, &repo, &["--json", "show", "TM-2"]).stdout).unwrap();
    assert_eq!(
        shown["data"]["fields"]["priority"], "none",
        "one undo reverts all"
    );
    assert_eq!(shown["data"]["parent"], Value::Null);
    assert_eq!(shown["data"]["sets"], json!({}));
}

#[test]
fn an_edit_that_changes_nothing_writes_nothing() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);
    let (code, _) = run(&scratch, &repo, &["TM-2", "--label", "cli"]);
    assert_eq!(code, Some(0));
    let before = ops(&store);

    let (code, doc) = run(
        &scratch,
        &repo,
        &[
            "TM-2",
            "--set",
            "priority=none",
            "--label",
            "CLI",
            "--unset",
            "assignee",
            "--no-parent",
        ],
    );
    assert_eq!(code, Some(0), "{doc}");
    assert_eq!(doc["data"]["changed"], json!([]));
    assert_eq!(doc["data"]["batch"], Value::Null);
    assert_eq!(ops(&store), before);
    let out = tm(&scratch, &repo, &["edit", "TM-2", "--remove-label", "nope"]);
    assert_eq!(text(&out.stdout), "TM-2: nothing changed\n");
}

#[test]
fn a_field_reads_stdin_without_its_trailing_newline() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);
    let out = piped(
        &scratch,
        &repo,
        &["TM-2", "--set", "description=-"],
        "line one\nline two\n",
    );
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["data"]["changed"][0]["after"], "line one\nline two");

    let out = piped(&scratch, &repo, &["TM-2", "--set", "description=-"], " \n");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "invalid_value", "{doc}");
    assert_eq!(doc["field"], "description");
    assert!(
        doc["reason"].as_str().unwrap().contains("--unset"),
        "a blank value points to clearing the field: {doc}"
    );

    let out = piped(
        &scratch,
        &repo,
        &["TM-2", "--set", "title=-", "--set", "description=-"],
        "x",
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "invalid_value", "{doc}");
}

#[test]
fn append_adds_a_paragraph_after_a_blank_line() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);

    let (code, doc) = run(&scratch, &repo, &["TM-2", "--append", "description=first"]);
    assert_eq!(code, Some(0), "{doc}");
    assert_eq!(
        doc["data"]["changed"][0]["after"], "first",
        "an empty field takes it whole"
    );

    let out = piped(
        &scratch,
        &repo,
        &["TM-2", "--append", "description=-", "--label", "plan"],
        "second\nline\n",
    );
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["data"]["changed"][0]["before"], "first");
    assert_eq!(doc["data"]["changed"][0]["after"], "first\n\nsecond\nline");

    let (_, doc) = run(&scratch, &repo, &["TM-2", "--set", "description=ends\n\n"]);
    assert_eq!(doc["data"]["changed"][0]["after"], "ends\n\n");
    let (_, doc) = run(&scratch, &repo, &["TM-2", "--append", "description=next"]);
    assert_eq!(
        doc["data"]["changed"][0]["after"], "ends\n\nnext",
        "one blank line, whatever the text ended with"
    );

    let before = ops(&store);
    for (args, field) in [
        (&["TM-2", "--append", "title=more"][..], "title"),
        (&["TM-2", "--append", "description= "], "description"),
        (
            &[
                "TM-2",
                "--append",
                "description=a",
                "--set",
                "description=b",
            ],
            "description",
        ),
        (&["TM-2", "--append", "bogus=x"], "bogus"),
    ] {
        let (code, doc) = run(&scratch, &repo, args);
        assert_eq!(code, Some(1), "{args:?}: {doc}");
        assert!(
            ["invalid_value", "unknown_field"].contains(&doc["error"].as_str().unwrap()),
            "{args:?}: {doc}"
        );
        assert_eq!(doc["field"], field, "{args:?}: {doc}");
    }
    let out = piped(
        &scratch,
        &repo,
        &["TM-2", "--append", "description=-"],
        "\n",
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        doc["reason"].as_str().unwrap().contains("text to add"),
        "{doc}"
    );
    assert_eq!(ops(&store), before, "a refused append writes nothing");
}

#[test]
fn a_fix_pasted_with_its_placeholder_writes_nothing() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);
    let before = ops(&store);
    for args in [
        &["edit", "TM-2", "--set", "priority=<value>"][..],
        &["edit", "TM-2", "--append", "description=<value>"],
        &["edit", "TM-2", "--label", "<label>"],
        &["create", "--type", "task", "--title", "<title>"],
    ] {
        let out = tm(&scratch, &repo, &[&["--json"], args].concat());
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            doc["message"].as_str().unwrap().contains("placeholder"),
            "{args:?}: {doc}"
        );
    }
    let out = jace(&scratch, &repo, &["--json", "start", "TM-2"])
        .env("TM_AGENT", "<name>")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "no_identity", "{doc}");
    assert!(
        doc["message"].as_str().unwrap().contains("placeholder"),
        "{doc}"
    );
    assert_eq!(ops(&store), before, "nothing wrote");

    let (code, doc) = run(
        &scratch,
        &repo,
        &["TM-2", "--set", "description=<b>bold</b>"],
    );
    assert_eq!(code, Some(0), "markup is text: {doc}");
}

#[test]
fn an_edit_refuses_what_another_command_or_the_store_owns() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);
    let before = ops(&store);

    let (code, doc) = run(&scratch, &repo, &["TM-2", "--set", "status=done"]);
    assert_eq!(code, Some(1));
    assert_eq!(doc["error"], "use_move", "{doc}");
    assert_eq!(doc["fix"], "tm move TM-2 done");

    let (_, doc) = run(&scratch, &repo, &["TM-2", "--unset", "title"]);
    assert_eq!(doc["error"], "missing_fields", "{doc}");
    assert_eq!(
        doc["message"],
        "Issue TM-2 is missing required fields: title"
    );
    assert_eq!(doc["key"], "TM-2");
    assert_eq!(doc["source"], Value::Null);
    assert!(
        doc["issue"].as_str().unwrap().parse::<uuid::Uuid>().is_ok(),
        "{doc}"
    );

    let (code, _) = run(&scratch, &repo, &["TM-2", "--parent", "TM-1"]);
    assert_eq!(code, Some(0));
    let (_, doc) = run(&scratch, &repo, &["TM-1", "--parent", "TM-2"]);
    assert_eq!(doc["error"], "cycle", "{doc}");
    assert_eq!(
        doc["message"],
        "parent would close a cycle: TM-1 -> TM-2 -> TM-1"
    );
    assert_eq!(doc["keys"], json!(["TM-1", "TM-2", "TM-1"]));
    assert_eq!(doc["path"].as_array().unwrap().len(), 3, "{doc}");

    for twice in [
        &["TM-2", "--set", "assignee=a", "--unset", "assignee"][..],
        &["TM-2", "--set", "assignee=a", "--set", "assignee=b"],
    ] {
        let (_, doc) = run(&scratch, &repo, twice);
        assert_eq!(doc["error"], "invalid_value", "{doc}");
        assert_eq!(doc["message"], "assignee is given more than once");
    }
    let (_, doc) = run(
        &scratch,
        &repo,
        &["TM-2", "--set", "status=todo", "--set", "status=done"],
    );
    assert_eq!(doc["message"], "status is given more than once", "{doc}");

    for usage in [
        &["TM-2"][..],
        &["TM-2", "--set", "labels=x"],
        &["TM-2", "--unset", "parent"],
        &["TM-2", "--parent", "TM-1", "--no-parent"],
    ] {
        let out = tm(&scratch, &repo, &[&["--json", "edit"], usage].concat());
        assert_eq!(out.status.code(), Some(2), "{usage:?}: {out:?}");
    }
    assert_eq!(ops(&store), before + 1, "only the one parent edit wrote");
}

#[test]
fn a_field_given_as_a_flag_is_set() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);
    let field = |key: &str, name: &str| {
        let shown = tm(&scratch, &repo, &["--json", "show", key]);
        let doc: Value = serde_json::from_slice(&shown.stdout).unwrap();
        doc["data"]["fields"][name].clone()
    };
    let done = |args: &[&str]| {
        let out = tm(&scratch, &repo, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    };

    let created = [
        "create",
        "--priority",
        "high",
        "--type=bug",
        "--status",
        "in_progress",
        "--title=--priority is refused",
        "--description",
        "- one\n- two",
        "--label",
        "x",
    ];
    done(&created);
    for (name, value) in [
        ("priority", "high"),
        ("type", "bug"),
        ("status", "in_progress"),
        ("title", "--priority is refused"),
        ("description", "- one\n- two"),
    ] {
        assert_eq!(field("TM-3", name), value, "{name}");
    }

    done(&["--json", "edit", "--title=a=b", "TM-3", "--type", "task"]);
    assert_eq!(field("TM-3", "title"), "a=b");
    assert_eq!(field("TM-3", "type"), "task");
    done(&["move", "TM-3", "--assignee", "jace", "done"]);
    assert_eq!(field("TM-3", "assignee"), "jace");
    assert_eq!(field("TM-3", "status"), "done");

    let edit = ["edit", "TM-3", "--description", "-"];
    let out = tm_piped(&scratch, &repo, &edit, "from stdin\n");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(field("TM-3", "description"), "from stdin");

    // Refused as the same --set is.
    for args in [
        &["edit", "TM-3", "--priority", "soon"][..],
        &["edit", "TM-3", "--priority", "low", "--priority", "high"],
        &[
            "edit",
            "TM-3",
            "--priority",
            "low",
            "--set",
            "priority=high",
        ],
        &["edit", "TM-3", "--priority", "<value>"],
    ] {
        let set: Vec<String> = (args.iter())
            .map(|arg| arg.replace("--priority", "--set"))
            .scan(false, |after, arg| {
                let value = std::mem::replace(after, arg == "--set") && !arg.contains('=');
                Some(if value {
                    format!("priority={arg}")
                } else {
                    arg
                })
            })
            .collect();
        let set: Vec<&str> = set.iter().map(String::as_str).collect();
        let (flag, same) = (tm(&scratch, &repo, args), tm(&scratch, &repo, &set));
        assert!(!flag.status.success(), "{args:?}");
        assert_eq!(flag, same, "{args:?} and {set:?}");
    }
}

#[test]
fn a_field_flag_that_sets_nothing_is_pointed_at_what_does() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);
    let before = ops(&store);

    for (args, field, fix) in [
        (
            &["edit", "TM-2", "--assignee", "--label", "x"][..],
            "assignee",
            "tm edit TM-2 --set 'assignee=<value>' --label x --json",
        ),
        (
            &["edit", "TM-2", "--assignee", "--label=-x"],
            "assignee",
            "tm edit TM-2 --set 'assignee=<value>' --label=-x --json",
        ),
        (
            &["edit", "TM-2", "--priority="],
            "priority",
            "tm edit TM-2 --set 'priority=<value>' --json",
        ),
        (
            &["edit", "TM-2", "--priority", ""],
            "priority",
            "tm edit TM-2 --set 'priority=<value>' --json",
        ),
        (
            &["edit", "TM-2", "--status", "done", "--if-version", "3"],
            "status",
            "tm move TM-2 --if-version 3 --json done",
        ),
        (
            &["edit", "TM-2", "--status", "done", "--if-version=3"],
            "status",
            "tm move TM-2 --if-version 3 --json done",
        ),
        (
            &["move", "--status", "done", "TM-2"],
            "status",
            "tm move TM-2 --json done",
        ),
        (
            &["move", "TM-2", "todo", "--status"],
            "status",
            "tm move TM-2 todo --json",
        ),
        (
            &["edit", "TM-2", "--status"],
            "status",
            "tm move TM-2 --json '<status>'",
        ),
        (
            &["edit", "TM-2", "--priority", "high", "--status", "done"],
            "status",
            "tm move TM-2 --set priority=high --json done",
        ),
        (
            &["edit", "TM-2", "--status", "done", "--description", "-"],
            "status",
            "tm move TM-2 --set description=- --json done",
        ),
        (
            &["edit", "TM-2", "--status", "-"],
            "status",
            "tm move TM-2 --json '<status>'",
        ),
    ] {
        let out = tm(&scratch, &repo, &[&["--json"], args].concat());
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"], "usage", "{doc}");
        assert_eq!(doc["fix"], fix, "{args:?}");
        assert_eq!(doc["field"], field, "{args:?}");
    }

    // More than tm move can do in one line, or two Statuses.
    for args in [
        &["edit", "TM-2", "--status", "done", "--label", "x"][..],
        &["edit", "TM-2", "--status", "todo", "--status", "done"],
        &["move", "TM-2", "done", "--status", "todo"],
        &["edit", "TM-2", "--status", "done", "--plan", "p.md"],
    ] {
        let (code, doc) = tm_json(&scratch, &repo, args);
        assert_eq!(code, Some(2), "{args:?}: {doc}");
        let message = doc["message"].as_str().unwrap();
        assert!(
            message.ends_with("the Status changes with tm move ISSUE STATUS"),
            "{args:?}: {doc}"
        );
        assert_eq!(doc["fix"], Value::Null, "{args:?}");
    }

    // Only what can be cleared is said to clear.
    for (field, clears) in [("assignee", true), ("priority", false), ("title", false)] {
        let (_, doc) = run(&scratch, &repo, &["TM-2", &format!("--{field}=")]);
        let message = doc["message"].as_str().unwrap();
        assert_eq!(message.contains("--unset"), clears, "{field}: {doc}");
    }

    let out = tm(&scratch, &repo, &["edit", "TM-2", "--status", "done"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stderr),
        "tm: tm edit has no --status flag; the Status changes with tm move ISSUE STATUS\n  \
         fix: tm move TM-2 done\n"
    );
    assert_eq!(ops(&store), before, "nothing wrote");
}

#[test]
fn a_plan_flag_never_stores_the_name_of_its_file() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);
    let before = ops(&store);
    let recorded = "a plan is a file's text, recorded with tm plan ISSUE --from FILE";

    for (args, fix) in [
        (
            &["edit", "TM-2", "--plan", "my plan.md"][..],
            json!("tm plan TM-2 --from 'my plan.md' --json"),
        ),
        (
            &["edit", "TM-2", "--plan=-p.md"],
            json!("tm plan TM-2 --from=-p.md --json"),
        ),
        (
            &["edit", "TM-2", "--plan=p.md", "--priority", "low"],
            Value::Null,
        ),
        (&["edit", "TM-2", "--plan"], Value::Null),
        (
            &["create", "--type", "task", "--title", "x", "--plan", "p.md"],
            Value::Null,
        ),
    ] {
        let (code, doc) = tm_json(&scratch, &repo, args);
        assert_eq!(code, Some(2), "{args:?}: {doc}");
        let message = doc["message"].as_str().unwrap();
        assert!(message.ends_with(recorded), "{args:?}: {doc}");
        assert_eq!(doc["fix"], fix, "{args:?}");
    }
    let (_, doc) = run(
        &scratch,
        &repo,
        &["TM-2", "--status", "done", "--plan", "p.md"],
    );
    assert_eq!(doc["fix"], Value::Null, "{doc}");
    assert_eq!(ops(&store), before, "nothing wrote");
}

#[test]
fn a_value_starting_with_a_dash_is_joined_to_its_flag() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);

    let (code, doc) = run(&scratch, &repo, &["TM-2", "--description", "-text"]);
    assert_eq!(code, Some(2), "{doc}");
    assert_eq!(doc["error"], "usage", "{doc}");
    assert_eq!(
        doc["message"],
        "--description needs a value; one starting with - is joined to it, as --description=VALUE; --unset description clears it"
    );
    assert_eq!(doc["fix"], Value::Null, "{doc}");
    let (_, doc) = run(&scratch, &repo, &["TM-2", "--description=-text"]);
    assert_eq!(doc["data"]["changed"][0]["after"], "-text", "{doc}");
}

#[test]
fn a_flag_tm_cannot_point_at_set_keeps_clap_error() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);

    // A field --set cannot write, a near miss, another command, a flag after --.
    for (args, tip) in [
        (
            &["edit", "TM-2", "--reporter", "x"][..],
            "unexpected argument '--reporter'",
        ),
        (
            &["edit", "TM-2", "--shortlist", "x"],
            "unexpected argument '--shortlist'",
        ),
        (
            &["edit", "TM-2", "--labels", "x"],
            "a similar argument exists: '--label'",
        ),
        (
            &["ready", "--priority", "low"],
            "unexpected argument '--priority'",
        ),
        (
            &["create", "--title", "x", "--", "--priority", "low"],
            "unexpected argument '--priority'",
        ),
    ] {
        let out = tm(&scratch, &repo, args);
        assert_eq!(out.status.code(), Some(2));
        assert!(text(&out.stderr).contains(tip), "{args:?}: {out:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let out = jace(&scratch, &repo, &["--json", "edit", "TM-2", "--title"])
            .arg(std::ffi::OsStr::from_bytes(b"caf\xe9"))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["fix"], "tm edit --help", "{doc}");

        let args = [
            "--json",
            "edit",
            "TM-2",
            "--description-file",
            "f",
            "--label",
        ];
        let out = jace(&scratch, &repo, &args)
            .arg(std::ffi::OsStr::from_bytes(b"\xff"))
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["fix"], "tm edit --help", "{doc}");
    }
}

#[test]
fn labels_match_as_the_store_keys_them() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);
    let (_, doc) = run(&scratch, &repo, &["TM-2", "--label", " Équipe "]);
    assert_eq!(doc["data"]["changed"][0]["after"], json!(["Équipe"]));

    let (_, doc) = run(&scratch, &repo, &["TM-2", "--remove-label", "équipe"]);
    assert_eq!(
        doc["data"]["changed"],
        json!([{ "field": "labels", "before": ["Équipe"], "after": [] }])
    );

    let (_, doc) = run(
        &scratch,
        &repo,
        &["TM-2", "--label", "x", "--remove-label", " X"],
    );
    assert_eq!(doc["error"], "invalid_value", "{doc}");
}

#[test]
fn unset_refuses_a_field_it_cannot_clear() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);
    let (_, doc) = run(&scratch, &repo, &["TM-2", "--unset", "priority"]);
    assert_eq!(doc["error"], "invalid_value", "{doc}");
    assert_eq!(doc["field"], "priority");

    let (_, doc) = run(&scratch, &repo, &["TM-2", "--unset", "asignee"]);
    assert_eq!(doc["error"], "unknown_field", "{doc}");

    let (_, doc) = run(&scratch, &repo, &["TM-2", "--set", "status=In Progress"]);
    assert_eq!(doc["fix"], "tm move TM-2 'In Progress'");
}

#[test]
fn unset_clears_a_field_the_scheme_no_longer_has() {
    let scratch = Scratch::new();
    let (repo, store) = two_issues(&scratch);
    let mut scheme = Scheme::built_in();
    scheme
        .fields
        .push(Field::custom("area", "Area", FieldType::Number, Vec::new()));
    let mut store = store.with_scheme(scheme);
    let issue = store.issue_by_key("TM-2").unwrap().unwrap();
    unpassed(
        store
            .append(Draft {
                actor: Actor::human("jace"),
                project: store.issue(issue).unwrap().unwrap().project,
                subject: issue,
                change: Change::SetField {
                    field: "area".into(),
                    label: String::new(),
                    value: json!(4),
                    value_label: None,
                },
            })
            .unwrap(),
    );

    let (code, doc) = run(&scratch, &repo, &["TM-2", "--unset", "area"]);
    assert_eq!(code, Some(0), "{doc}");
    assert_eq!(
        doc["data"]["changed"],
        json!([{ "field": "area", "before": 4, "after": null }])
    );
}

#[test]
fn an_edit_prints_one_line_per_change() {
    let scratch = Scratch::new();
    let (repo, _store) = two_issues(&scratch);
    let out = tm(
        &scratch,
        &repo,
        &["edit", "TM-2", "--set", "priority=high", "--label", "cli"],
    );
    let printed = text(&out.stdout);
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines[..2],
        ["TM-2  priority: none → high", "TM-2  labels: (none) → cli"]
    );
    assert!(
        lines[2].starts_with("undo this with: tm undo "),
        "{printed}"
    );

    let long = "a description longer than one line of a terminal, so it is summarized";
    let out = tm(
        &scratch,
        &repo,
        &["edit", "TM-2", "--set", &format!("description={long}")],
    );
    assert!(
        text(&out.stdout).starts_with("TM-2  description: changed (0 → 1 lines)\n"),
        "{out:?}"
    );
}
