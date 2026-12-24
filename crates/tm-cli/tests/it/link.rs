use std::fs;
use std::path::Path;

use serde_json::json;
use tm_core::Actor;
use tm_store::Store;

use crate::support::{Scratch, initialized, text, tm, tm_json as run, tm_piped, workspace_dir};

fn count(store: &Store, sql: &str) -> i64 {
    store
        .connection()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_link_type_the_workspaces_scheme_defines_is_written_named_and_carried() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    let scheme = workspace_dir(&scratch, &repo).join("scheme.toml");
    let defined = "[link_types.waits_for]\noutward = \"waits for\"\ninward = \"is waited for by\"\nreadiness = \"blocks\"\n";
    fs::write(&scheme, defined).unwrap();

    let (code, doc) = run(
        &scratch,
        &repo,
        &["link", "TM-1", "is", "waited", "for", "by", "TM-2"],
    );
    assert_eq!(code, Some(0), "{doc}");
    assert_eq!(doc["data"]["link"]["type"], "waits_for");
    assert_eq!(doc["data"]["link"]["name"], "is waited for by");
    let (_, doc) = run(&scratch, &repo, &["show", "TM-2"]);
    assert_eq!(doc["data"]["links"][0]["name"], "waits for", "{doc}");
    let ready = text(&tm(&scratch, &repo, &["ready"]).stdout);
    assert!(ready.contains("(unblocks TM-1 via waits_for)"), "{ready}");
    let history = text(&tm(&scratch, &repo, &["history", "TM-1"]).stdout);
    assert!(
        history.contains("linked: is waited for by TM-2"),
        "{history}"
    );
    let shown = text(&tm(&scratch, &repo, &["scheme"]).stdout);
    assert!(
        shown.contains(
            "Link type waits_for: waits for / is waited for by, readiness blocks (from the Workspace's Scheme)\n"
        ),
        "{shown}"
    );
    assert!(
        shown.contains("Link type relates_to: relates to / relates to\n"),
        "{shown}"
    );
    let primed = text(&tm(&scratch, &repo, &["prime"]).stdout);
    assert!(
        primed.contains("  Link types: waits_for (waits for / is waited for by, blocks)\n"),
        "{primed}"
    );

    let file = scratch.0.join("records.jsonl");
    fs::write(&file, tm(&scratch, &repo, &["export"]).stdout).unwrap();
    let (code, doc) = run(
        &scratch,
        &repo,
        &["import", "--records", file.to_str().unwrap()],
    );
    assert_eq!(code, Some(0), "an own export round-trips: {doc}");

    fs::write(&scheme, "").unwrap();
    let (_, doc) = run(&scratch, &repo, &["show", "TM-2"]);
    assert_eq!(
        doc["data"]["links"][0]["name"], "waits_for",
        "an unknown type is named by its id"
    );
    let (_, doc) = run(&scratch, &repo, &["show", "TM-1"]);
    assert_eq!(
        doc["data"]["links"][0]["name"], "is the target of waits_for from",
        "and from its target, not as if it were the source"
    );
    let history = text(&tm(&scratch, &repo, &["history", "TM-1"]).stdout);
    assert!(
        history.contains("linked: is the target of waits_for from TM-2"),
        "{history}"
    );
    let (code, doc) = run(
        &scratch,
        &repo,
        &["import", "--records", file.to_str().unwrap()],
    );
    assert_eq!(code, Some(1));
    assert!(
        doc["message"]
            .as_str()
            .unwrap()
            .contains("define it under [link_types.waits_for] in the Workspace's Scheme file"),
        "{doc}"
    );
    let (code, doc) = run(&scratch, &repo, &["link", "TM-2", "waits", "for", "TM-1"]);
    assert_eq!(
        (code, &doc["error"]),
        (Some(1), &json!("invalid_value")),
        "{doc}"
    );
    assert!(
        doc["message"].as_str().unwrap().contains("[link_types]"),
        "{doc}"
    );
    assert_eq!(doc["fix"], serde_json::Value::Null, "{doc}");
    unlinks_a_dropped_type_by_its_id(&scratch, &repo);
}

#[test]
fn a_link_name_nearly_right_is_refused_with_the_line_that_works() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    for (verb, fix) in [
        ("link", "tm link TM-2 'relates to' TM-1"),
        ("unlink", "tm unlink TM-2 'relates to' TM-1"),
    ] {
        let (code, doc) = run(&scratch, &repo, &[verb, "TM-2", "related", "TM-1"]);
        assert_eq!((code, &doc["fix"]), (Some(1), &json!(fix)), "{doc}");
        let message = doc["message"].as_str().unwrap();
        assert!(message.contains("valid: blocks, is blocked by"), "{doc}");
    }
}

/// TM-2 holds a `waits_for` Link to TM-1 that the Scheme no longer defines.
fn unlinks_a_dropped_type_by_its_id(scratch: &Scratch, repo: &Path) {
    let (code, doc) = run(scratch, repo, &["unlink", "TM-2", "waits_fro", "TM-1"]);
    assert_eq!(
        (code, &doc["error"]),
        (Some(1), &json!("invalid_value")),
        "a typo names no held Link: {doc}"
    );
    let (code, doc) = run(scratch, repo, &["unlink", "TM-1", "waits_for", "TM-2"]);
    assert_eq!(
        (code, &doc["error"]),
        (Some(1), &json!("not_linked")),
        "a dropped type's id reads from its source alone: {doc}"
    );
    assert!(
        doc["message"]
            .as_str()
            .unwrap()
            .contains("tm unlink TM-2 waits_for TM-1"),
        "{doc}"
    );
    let out = tm(scratch, repo, &["unlink", "TM-2", "waits_for", "TM-1"]);
    assert!(
        out.status.success(),
        "a held Link of a type the Scheme dropped is removed by its id: {out:?}"
    );
    let (_, doc) = run(scratch, repo, &["show", "TM-2"]);
    assert_eq!(doc["data"]["links"], json!([]));
}

#[test]
fn show_says_a_fallback_is_no_longer_needed_once_its_source_succeeds() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["plan", "fallback"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    fs::write(
        workspace_dir(&scratch, &repo).join("scheme.toml"),
        "[link_types.falls_back]\noutward = \"falls back to\"\ninward = \"is the fallback for\"\nreadiness = \"on_failure\"\n",
    )
    .unwrap();
    let run_text = |args: &[&str]| text(&tm(&scratch, &repo, args).stdout);
    run_text(&["link", "TM-1", "falls", "back", "to", "TM-2"]);
    let state = |key: &str| {
        let (_, doc) = run(&scratch, &repo, &["show", key]);
        doc["data"]["links"][0]["fallback"].clone()
    };
    let shown = run_text(&["show", "TM-2"]);
    assert!(
        shown.contains("is the fallback for TM-1 (this fallback waits until it is cancelled)"),
        "{shown}"
    );
    assert_eq!(state("TM-2"), "waiting");
    let ready = run_text(&["ready"]);
    assert!(ready.contains("(unblocks TM-2 if cancelled)"), "{ready}");
    let fallback = "succeeded, so this fallback is no longer needed";
    run_text(&["move", "TM-1", "done"]);
    let shown = run_text(&["show", "TM-2"]);
    assert!(
        shown.contains(&format!("is the fallback for TM-1 (done, {fallback})")),
        "{shown}"
    );
    assert_eq!(state("TM-2"), "not_needed");
    assert!(
        !run_text(&["show", "TM-1"]).contains(fallback),
        "only the fallback's end says it"
    );
    assert_eq!(state("TM-1"), json!(null));
    run_text(&["move", "TM-1", "cancelled"]);
    assert_eq!(state("TM-2"), "released");
    let shown = run_text(&["show", "TM-2"]);
    assert!(
        shown.contains("(cancelled, failed, so this fallback can start)"),
        "{shown}"
    );
}

#[test]
fn a_link_written_from_either_end_is_one_link() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }

    let (code, doc) = run(
        &scratch,
        &repo,
        &["link", "TM-2", "is", "blocked", "by", "TM-1"],
    );
    assert_eq!(code, Some(0), "{doc}");
    assert_eq!(doc["data"]["link"]["type"], "blocks");
    assert_eq!(doc["data"]["link"]["name"], "is blocked by");
    assert_eq!(doc["data"]["link"]["from"]["key"], "TM-2");
    let batch = doc["data"]["batch"].as_str().unwrap().to_owned();
    let (code, doc) = run(&scratch, &repo, &["link", "TM-1", "BLOCKS", "TM-2"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        doc["data"]["link"]["name"], "blocks",
        "the canonical name, not as typed"
    );
    assert_eq!(count(&store, "SELECT count(*) FROM links"), 1);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM field_versions WHERE field = 'links'"
        ),
        1
    );
    let logged: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM ops WHERE op_id = unhex(replace(?1, '-', ''))",
            [&batch],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(logged, 1, "the batch names the Link's operation");

    let (_, doc) = run(&scratch, &repo, &["show", "TM-2"]);
    assert_eq!(doc["data"]["links"][0]["name"], "is blocked by");

    let out = tm(&scratch, &repo, &["unlink", "TM-1", "blocks", "TM-2"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).starts_with("TM-1 no longer blocks TM-2\nundo this with: tm undo "),
        "{out:?}"
    );
    assert_eq!(count(&store, "SELECT count(*) FROM links"), 0);
}

#[test]
fn unlinking_a_link_the_pair_does_not_hold_writes_nothing() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    run(&scratch, &repo, &["link", "TM-1", "relates_to", "TM-2"]);
    let before = count(&store, "SELECT count(*) FROM ops");

    let (code, doc) = run(
        &scratch,
        &repo,
        &["unlink", "TM-2", "is", "blocked", "by", "TM-1"],
    );
    assert_eq!(code, Some(1));
    assert_eq!(doc["error"], "not_linked", "{doc}");
    assert_eq!(doc["type"], "blocks");
    assert_eq!(doc["held"], json!(["relates to"]));
    assert_eq!(count(&store, "SELECT count(*) FROM ops"), before);

    let (code, _) = run(
        &scratch,
        &repo,
        &["unlink", "TM-2", "relates", "to", "TM-1"],
    );
    assert_eq!(code, Some(0), "a symmetric Link unlinks from either end");
    assert_eq!(count(&store, "SELECT count(*) FROM links"), 0);

    run(&scratch, &repo, &["link", "TM-1", "blocks", "TM-2"]);
    let before = count(&store, "SELECT count(*) FROM ops");
    let (code, doc) = run(&scratch, &repo, &["unlink", "TM-2", "blocks", "TM-1"]);
    assert_eq!(code, Some(1), "the Link runs the other way: {doc}");
    assert_eq!(doc["held"], json!(["is blocked by"]));
    assert_eq!(count(&store, "SELECT count(*) FROM ops"), before);
}

#[test]
fn link_refuses_an_unknown_name_too_few_words_and_a_cycle() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    let (code, doc) = run(&scratch, &repo, &["link", "TM-1", "unblocks", "TM-2"]);
    assert_eq!(code, Some(1));
    assert_eq!(doc["error"], "invalid_value", "{doc}");
    assert!(
        doc["allowed"]
            .as_array()
            .unwrap()
            .contains(&json!("is blocked by"))
    );
    let (code, doc) = run(&scratch, &repo, &["link", "TM-1", "TM-2"]);
    assert_eq!(
        (code, doc["error"].as_str()),
        (Some(2), Some("usage")),
        "{doc}"
    );
    let (code, doc) = run(&scratch, &repo, &["link", "TM-1", "blocks", "TM-9"]);
    assert_eq!(
        (code, doc["error"].as_str()),
        (Some(1), Some("not_found")),
        "{doc}"
    );

    run(&scratch, &repo, &["link", "TM-1", "blocks", "TM-2"]);
    let (code, doc) = run(&scratch, &repo, &["link", "TM-2", "blocks", "TM-1"]);
    assert_eq!(code, Some(1));
    assert_eq!(doc["error"], "cycle", "{doc}");
    assert_eq!(
        doc["message"],
        "blocks would close a cycle: TM-2 -> TM-1 -> TM-2"
    );
}

#[test]
fn a_parent_that_closes_a_held_cycle_is_refused_before_piped_text_is_read() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    for title in ["a", "b"] {
        store
            .create_issue(&Actor::human("jace"), project, "task", title)
            .unwrap();
    }
    fs::write(
        workspace_dir(&scratch, &repo).join("scheme.toml"),
        "[link_types.after_all]\noutward = \"comes after all of\"\ninward = \"comes before\"\nreadiness = \"waits_for_children\"\n",
    )
    .unwrap();
    let (code, doc) = run(&scratch, &repo, &["link", "TM-1", "after_all", "TM-2"]);
    assert_eq!(code, Some(0), "{doc}");
    let out = tm_piped(
        &scratch,
        &repo,
        &[
            "--json",
            "edit",
            "TM-2",
            "--parent",
            "TM-1",
            "--set",
            "description=-",
        ],
        " \n",
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "cycle", "{doc}");
}
