//! Scheme fields of type `issue_reference`: given by Key or id, shown by
//! Key, filtered, and carried through export and import.

use std::collections::BTreeSet;
use std::fs;

use serde_json::json;
use uuid::Uuid;

use crate::support::{Scratch, data, doc, initialized, ok, tm, tm_piped, workspace_dir};

#[test]
fn an_issue_reference_field_is_given_and_shown_by_key() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    fs::write(
        workspace_dir(&scratch, &repo).join("scheme.toml"),
        "[fields.found_in]\ntype = \"issue_reference\"\n",
    )
    .unwrap();
    let run = |args: &[&str]| tm(&scratch, &repo, args);
    let new = |title: &str, more: &[&str]| {
        let args = [
            &["--json", "create", "--type", "task", "--title", title],
            more,
        ]
        .concat();
        let out = run(&args);
        assert!(out.status.success(), "{out:?}");
        data(&out)["id"].as_str().unwrap().to_owned()
    };
    let first = new("first", &[]);
    new("second", &["--set", "found_in=tm-1"]);
    let third = new("third", &[]);

    let shown = run(&["--json", "show", "TM-2"]);
    assert_eq!(
        data(&shown)["fields"]["found_in"],
        json!(first),
        "{shown:?}"
    );
    assert_eq!(
        data(&shown)["references"],
        json!({"found_in": {"id": first, "key": "TM-1"}}),
        "{shown:?}"
    );
    let shown = String::from_utf8_lossy(&run(&["show", "TM-2"]).stdout).into_owned();
    assert!(shown.contains("found_in: TM-1\n"), "{shown}");

    let unchanged = run(&[
        "--json",
        "edit",
        "TM-2",
        "--set",
        &format!("found_in={first}"),
    ]);
    assert_eq!(data(&unchanged)["changed"], json!([]), "{unchanged:?}");
    let piped = tm_piped(
        &scratch,
        &repo,
        &["--json", "edit", "TM-2", "--set", "found_in=-"],
        "TM-3\n",
    );
    assert_eq!(
        data(&piped)["changed"],
        json!([{
            "field": "found_in",
            "before": {"id": first, "key": "TM-1"},
            "after": {"id": third, "key": "TM-3"},
        }]),
        "{piped:?}"
    );
    let moved = run(&["move", "TM-2", "in_progress", "--set", "found_in=TM-1"]);
    let moved = String::from_utf8_lossy(&moved.stdout).into_owned();
    assert!(moved.contains("TM-2  found_in: TM-3 → TM-1"), "{moved}");
    let history = String::from_utf8_lossy(&run(&["history", "TM-2"]).stdout).into_owned();
    for line in [
        "found_in: TM-1",
        "found_in: TM-1 → TM-3",
        "found_in: TM-3 → TM-1",
    ] {
        assert!(history.contains(line), "{line}: {history}");
    }

    for (args, code, message) in [
        (
            &["edit", "TM-2", "--set", "found_in=TM-9"][..],
            "not_found",
            "TM-9",
        ),
        (
            &["edit", "TM-2", "--set", "found_in=TM-2"],
            "invalid_value",
            "cannot refer to the Issue itself",
        ),
    ] {
        let error = doc(&run(&[&["--json"], args].concat()));
        assert_eq!(error["error"], code, "{args:?}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(message),
            "{args:?}: {error}"
        );
    }
    let found = run(&["--json", "list", "has:found_in"]);
    assert_eq!(data(&found)["total"], 1, "{found:?}");
}

#[test]
fn a_blank_issue_reference_points_at_unset() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    fs::write(
        workspace_dir(&scratch, &repo).join("scheme.toml"),
        "[fields.found_in]\ntype = \"issue_reference\"\n",
    )
    .unwrap();
    let run = |args: &[&str]| doc(&tm(&scratch, &repo, &[&["--json"], args].concat()));
    let create = ["create", "--type", "task", "--title", "one", "--set"];
    let refused = run(&[&create[..], &["found_in= "]].concat());
    assert_eq!(
        refused["message"], "found_in is blank; leave the field out",
        "{refused}"
    );
    run(&create[..5]);
    let refused = run(&["edit", "tm-1", "--set", "found_in="]);
    assert_eq!(refused["error"], "invalid_value", "{refused}");
    assert_eq!(
        refused["message"], "found_in is blank; clear it with --unset found_in",
        "{refused}"
    );
    assert_eq!(refused["fix"], "tm edit tm-1 --unset found_in", "{refused}");
}

#[test]
fn a_reference_naming_no_issue_is_marked_where_shown() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_dir(&scratch, &repo).join("scheme.toml");
    fs::write(&scheme, "[fields.found_in]\ntype = \"text\"\n").unwrap();
    let run = |args: &[&str]| tm(&scratch, &repo, args);
    let create = [
        "create",
        "--type",
        "task",
        "--title",
        "one",
        "--set",
        "found_in=TM-1",
    ];
    assert!(run(&create).status.success());
    fs::write(&scheme, "[fields.found_in]\ntype = \"issue_reference\"\n").unwrap();

    let shown = run(&["--json", "show", "TM-1"]);
    assert_eq!(
        data(&shown)["references"],
        json!({"found_in": {"id": "TM-1", "key": null, "missing": true}}),
        "{shown:?}"
    );
    let text = |args: &[&str]| String::from_utf8_lossy(&run(args).stdout).into_owned();
    let shown = text(&["show", "TM-1"]);
    assert!(
        shown.contains("found_in: TM-1 (names no Issue)\n"),
        "{shown}"
    );
    let history = text(&["history", "TM-1"]);
    assert!(
        history.contains("found_in: TM-1 (names no Issue)"),
        "{history}"
    );
    let edited = text(&["edit", "TM-1", "--unset", "found_in"]);
    assert!(
        edited.contains("found_in: TM-1 (names no Issue) → (none)"),
        "{edited}"
    );
}

#[test]
fn a_kept_id_counts_as_a_reference_only_as_a_held_issues_id() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_dir(&scratch, &repo).join("scheme.toml");
    fs::write(&scheme, "[fields.found_in]\ntype = \"text\"\n").unwrap();
    let run = |args: &[&str]| tm(&scratch, &repo, args);
    let create = |set: &[&str]| {
        let args = [&["--json", "create", "--type", "task", "--title", "t"], set].concat();
        let out = run(&args);
        assert!(out.status.success(), "{out:?}");
        data(&out)["id"].as_str().unwrap().to_owned()
    };
    let first = create(&[]);
    let gone = Uuid::now_v7().to_string();
    create(&["--set", &format!("found_in={gone}")]);
    let spellings = [first.replace('-', ""), first.to_uppercase()];
    for spelling in &spellings {
        create(&["--set", &format!("found_in={spelling}")]);
    }
    fs::write(&scheme, "[fields.found_in]\ntype = \"issue_reference\"\n").unwrap();

    let text = |args: &[&str]| String::from_utf8_lossy(&run(args).stdout).into_owned();
    for (key, value) in [
        ("TM-2", &gone),
        ("TM-3", &spellings[0]),
        ("TM-4", &spellings[1]),
    ] {
        let shown = text(&["show", key]);
        assert!(
            shown.contains(&format!("found_in: {value} (names no Issue)\n")),
            "{shown}"
        );
    }
    let found = data(&run(&["--json", "list", &format!("found_in:{gone}")]))["issues"].clone();
    assert_eq!(
        found[0]["key"], "TM-2",
        "an id no Issue holds is matched as stored"
    );

    let file = scratch.0.join("records.jsonl");
    let exported = ok(run(&["export"])).stdout;
    for spelling in &spellings {
        assert!(
            String::from_utf8_lossy(&exported).contains(&format!("\"found_in\":\"{spelling}\"")),
            "a spelling no write stores is exported as it is: {spelling}"
        );
    }
    fs::write(&file, exported).unwrap();
    let refused = doc(&run(&[
        "--json",
        "import",
        "--records",
        file.to_str().unwrap(),
    ]));
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains(&format!("found_in holds {gone} as text")),
        "{refused}"
    );
}

#[test]
fn an_issue_reference_field_filters_by_key_or_id() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    fs::write(
        workspace_dir(&scratch, &repo).join("scheme.toml"),
        "[fields.found_in]\ntype = \"issue_reference\"\n",
    )
    .unwrap();
    let run = |args: &[&str]| tm(&scratch, &repo, &[&["--json"], args].concat());
    for args in [
        &["create", "--type", "task", "--title", "one"][..],
        &[
            "create",
            "--type",
            "task",
            "--title",
            "two",
            "--set",
            "found_in=TM-1",
        ],
        &["create", "--type", "task", "--title", "three"],
    ] {
        assert!(run(args).status.success(), "{args:?}");
    }
    let first = data(&run(&["show", "TM-1"]))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let keys = |filter: &str| {
        let found = run(&["list", filter]);
        assert!(found.status.success(), "{filter}: {found:?}");
        data(&found)["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|issue| issue["key"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    };
    for filter in [
        "found_in:TM-1",
        "found_in:tm-1",
        &format!("found_in:{first}"),
    ] {
        assert_eq!(keys(filter), ["TM-2"], "{filter}");
    }
    assert_eq!(keys("found_in:TM-3"), Vec::<String>::new());
    assert_eq!(keys("-found_in:TM-1"), ["TM-1", "TM-3"]);

    for (filter, code, message) in [
        ("found_in:TM-9", "not_found", "found_in: no Issue is TM-9"),
        ("found_in:x", "invalid_value", "an Issue's Key or id"),
    ] {
        let error = doc(&run(&["list", filter]));
        assert_eq!(error["error"], code, "{filter}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(message),
            "{filter}: {error}"
        );
    }
}

#[test]
fn an_issue_reference_beside_piped_text_is_resolved_before_stdin_is_read() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    fs::write(
        workspace_dir(&scratch, &repo).join("scheme.toml"),
        "[fields.found_in]\ntype = \"issue_reference\"\n",
    )
    .unwrap();
    let run = |args: &[&str]| tm(&scratch, &repo, &[&["--json"], args].concat());
    let piped = |args: &[&str], input: &str| {
        tm_piped(&scratch, &repo, &[&["--json"], args].concat(), input)
    };
    assert!(
        run(&["create", "--type", "task", "--title", "one"])
            .status
            .success()
    );
    let created = piped(
        &[
            "create",
            "--type",
            "task",
            "--title",
            "two",
            "--set",
            "found_in=-",
        ],
        "TM-1\n",
    );
    let first = data(&run(&["show", "TM-1"]))["id"].clone();
    assert_eq!(data(&created)["fields"]["found_in"], first, "{created:?}");

    let missing = piped(
        &[
            "edit",
            "TM-2",
            "--set",
            "found_in=TM-9",
            "--set",
            "description=-",
        ],
        "",
    );
    assert_eq!(doc(&missing)["error"], "not_found", "{missing:?}");

    let read = data(&run(&["show", "TM-2"]))["version"].to_string();
    assert!(
        run(&["create", "--type", "task", "--title", "three"])
            .status
            .success()
    );
    for target in ["found_in=TM-3", "found_in=TM-1"] {
        assert!(run(&["edit", "TM-2", "--set", target]).status.success());
    }
    for (args, piped_field) in [
        (&["edit", "TM-2"][..], "description=-"),
        (&["move", "TM-2", "in_progress"], "title=-"),
    ] {
        let flags = [
            "--if-version",
            &read,
            "--set",
            "found_in=TM-1",
            "--set",
            piped_field,
        ];
        let args = [args, &flags].concat();
        let out = piped(&args, "words\n");
        assert!(
            out.status.success(),
            "an unchanged reference is not stale: {out:?}"
        );
    }
}
