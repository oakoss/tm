use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, doc, initialized, jace, text, tm, tm_command, tm_piped, tm_pty};

/// `tm plan TM-1 --from -` given `plan` on stdin only after `meanwhile` ran,
/// so the plan is read from an Issue another write has since changed.
fn plan_racing(scratch: &Scratch, repo: &Path, plan: &str, meanwhile: &[&str]) -> Output {
    let mut child = jace(scratch, repo, &["--json", "plan", "TM-1", "--from", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Long enough for the child to read the Issue's version before stdin.
    std::thread::sleep(Duration::from_millis(800));
    let other = tm(scratch, repo, meanwhile);
    assert!(other.status.success(), "{other:?}");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(plan.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn a_plan_changed_while_the_file_was_read_is_not_overwritten() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let out = plan_racing(
        &scratch,
        &repo,
        "mine\n",
        &["edit", "TM-1", "--set", "plan=theirs"],
    );
    assert_eq!(doc(&out)["error"], "stale_value", "{out:?}");
    let shown = tm(&scratch, &repo, &["plan", "TM-1"]);
    assert_eq!(text(&shown.stdout), "theirs");

    // The unchanged path: the text matches the plan read, not the one written since.
    let out = plan_racing(
        &scratch,
        &repo,
        "theirs",
        &["edit", "TM-1", "--set", "plan=later"],
    );
    assert_eq!(doc(&out)["error"], "stale_value", "{out:?}");
    let shown = tm(&scratch, &repo, &["plan", "TM-1"]);
    assert_eq!(text(&shown.stdout), "later");
}

#[test]
fn a_piped_plan_comes_back_byte_for_byte() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let plan = "\x1b[31mred\x1b[0m\r\n\tstep two";
    let file = scratch.home().join("plan.md");
    fs::write(&file, plan).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["plan", "TM-1", "--from", file.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    let shown = tm(&scratch, &repo, &["plan", "TM-1"]);
    assert_eq!(text(&shown.stdout), plan);
    let shown = tm_pty(&scratch, &repo, &["plan", "TM-1"])
        .exp_eof()
        .unwrap();
    assert!(shown.starts_with("\\u{1b}[31mred\\u{1b}[0m"), "{shown:?}");
}

#[test]
fn a_plan_is_recorded_shown_searched_and_undone() {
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
    let file = scratch.home().join("plan.md");
    fs::write(&file, "# Plan\n\n1. Parse the filter\n2. Ask @kim\n").unwrap();
    let path = file.to_str().unwrap();

    let none = tm(&scratch, &repo, &["plan", "TM-1"]);
    assert_eq!(
        text(&none.stdout),
        "TM-1 has no plan; record one with tm plan TM-1 --from FILE\n"
    );
    let recorded = json(&["plan", "TM-1", "--from", path]);
    assert_eq!(recorded["data"]["lines"], 4, "{recorded}");
    assert_eq!(
        recorded["data"]["previous_lines"],
        Value::Null,
        "{recorded}"
    );
    let again = tm(&scratch, &repo, &["plan", "TM-1", "--from", path]);
    assert_eq!(text(&again.stdout), "TM-1: nothing changed\n", "{again:?}");

    let shown = tm(&scratch, &repo, &["show", "TM-1"]);
    assert!(
        text(&shown.stdout).contains("\nplan: 4 lines (tm plan TM-1)\n"),
        "{shown:?}"
    );
    let shown = json(&["show", "TM-1"]);
    assert_eq!(
        shown["data"]["fields"]["plan"],
        "# Plan\n\n1. Parse the filter\n2. Ask @kim\n"
    );
    assert_eq!(shown["data"]["mentions"], serde_json::json!([]), "{shown}");
    let printed = tm(&scratch, &repo, &["plan", "TM-1"]);
    assert_eq!(
        text(&printed.stdout),
        "# Plan\n\n1. Parse the filter\n2. Ask @kim\n"
    );
    let found = json(&["list", "plan:\"parse the filter\""]);
    assert_eq!(found["data"]["issues"][0]["key"], "TM-1", "{found}");

    let piped = tm_piped(
        &scratch,
        &repo,
        &["--json", "plan", "TM-1", "--from", "-"],
        "One step\n",
    );
    assert!(piped.status.success(), "{piped:?}");
    assert_eq!(doc(&piped)["data"]["previous_lines"], 4, "{piped:?}");
    let history = tm(&scratch, &repo, &["history", "TM-1"]);
    let logged = text(&history.stdout);
    assert!(
        logged.contains("Plan: changed (0 → 4 lines)") && logged.contains("(4 → 1 line"),
        "{logged}"
    );
    json(&["undo", doc(&piped)["data"]["batch"].as_str().unwrap()]);
    assert_eq!(
        json(&["plan", "TM-1"])["data"]["plan"],
        "# Plan\n\n1. Parse the filter\n2. Ask @kim\n"
    );
}

#[test]
fn a_blank_or_missing_plan_is_refused() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let blank = tm_piped(
        &scratch,
        &repo,
        &["--json", "plan", "TM-1", "--from", "-"],
        "  \n",
    );
    assert_eq!(doc(&blank)["error"], "invalid_value", "{blank:?}");
    assert!(
        doc(&blank)["message"]
            .as_str()
            .unwrap()
            .contains("stdin is blank"),
        "{blank:?}"
    );
    let gone = scratch.home().join("gone.md");
    let missing = tm(
        &scratch,
        &repo,
        &["--json", "plan", "TM-1", "--from", gone.to_str().unwrap()],
    );
    assert_eq!(doc(&missing)["error"], "io", "{missing:?}");
    let directory = tm(
        &scratch,
        &repo,
        &[
            "--json",
            "plan",
            "TM-1",
            "--from",
            scratch.home().to_str().unwrap(),
        ],
    );
    assert_eq!(doc(&directory)["error"], "io", "{directory:?}");
    let message = doc(&directory)["message"].as_str().unwrap().to_owned();
    assert!(
        message.ends_with("is not a regular file; pipe it in with --from -"),
        "{message}"
    );
    let shown = tm(&scratch, &repo, &["--json", "show", "TM-1"]);
    assert_eq!(doc(&shown)["data"]["fields"]["plan"], Value::Null);
}

#[test]
fn a_claim_keeps_another_agent_session_off_the_plan() {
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
    let file = scratch.home().join("plan.md");
    fs::write(&file, "the holder's plan\n").unwrap();
    let path = file.to_str().unwrap();
    let out = in_session("session-one-id", &["claim", "TM-1"]);
    assert!(out.status.success(), "{out:?}");
    let out = in_session("session-one-id", &["plan", "TM-1", "--from", path]);
    assert!(out.status.success(), "{out:?}");

    // Refused before stdin is read, which would otherwise be blank here.
    let out = in_session("session-two-id", &["--json", "plan", "TM-1", "--from", "-"]);
    assert_eq!(doc(&out)["error"], "already_claimed", "{out:?}");
    let out = in_session(
        "session-two-id",
        &["--json", "edit", "TM-1", "--set", "plan=other"],
    );
    assert_eq!(doc(&out)["error"], "already_claimed", "{out:?}");
    fs::write(&file, "the forcer's plan\n").unwrap();
    let out = in_session(
        "session-two-id",
        &["plan", "TM-1", "--from", path, "--force"],
    );
    assert!(out.status.success(), "{out:?}");
    let shown = in_session("session-two-id", &["plan", "TM-1"]);
    assert_eq!(text(&shown.stdout), "the forcer's plan\n", "{shown:?}");
}

#[test]
fn a_type_without_the_plan_field_is_refused() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    drop(store);
    let workspace = fs::read_dir(scratch.home().join("workspaces"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(
        workspace.join("scheme.toml"),
        "[types.task]\nworkflow = \"default\"\nfields = []\n",
    )
    .unwrap();
    let file = scratch.home().join("plan.md");
    fs::write(&file, "a plan\n").unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["--json", "plan", "TM-1", "--from", file.to_str().unwrap()],
    );
    assert_eq!(doc(&out)["error"], "invalid_value", "{out:?}");
    assert_eq!(doc(&out)["field"], "plan", "{out:?}");
    let message = doc(&out)["message"].as_str().unwrap().to_owned();
    assert!(message.contains("gives no plan field"), "{message}");
    let shown = tm(&scratch, &repo, &["plan", "TM-1"]);
    assert_eq!(
        text(&shown.stdout),
        "TM-1 has no plan, and its Scheme gives its type no plan field\n"
    );
}
