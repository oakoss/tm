//! `tm scheme check`: what a Scheme change would do, before it takes effect.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::json;
use tm_core::Actor;
use tm_store::scheme_file::{Source, resolve_all};
use tm_store::workspace::{PathProject, RepoFile, Workspace};

use crate::support::{Scratch, data, git, initialized, text, tm};

const AREA: &str = "[projects.TM.fields.area]\ntype = \"number\"\n";

/// `project`'s default Workflow with every built-in Status but `without`,
/// todo requiring `todo_requires`.
fn workflow(project: &str, todo_requires: &str, without: &str) -> String {
    let mut text =
        format!("[projects.{project}.workflows.default]\nstart = \"todo\"\nstatuses = [\n");
    for (id, category) in [
        ("triage", "triage"),
        ("todo", "todo"),
        ("in_progress", "active"),
        ("in_review", "active"),
        ("done", "done"),
        ("cancelled", "cancelled"),
    ] {
        if id == without {
            continue;
        }
        let requires = if id == "todo" { todo_requires } else { "" };
        let _ = writeln!(
            text,
            "  {{ id = \"{id}\", category = \"{category}\", requires = [{requires}] }},"
        );
    }
    text + "]\n"
}

/// The repo Scheme with `area`, todo requiring it.
fn todo_requires_area() -> String {
    format!("{AREA}{}", workflow("TM", "\"area\"", ""))
}

fn repo_scheme(repo: &Path, text: &str) {
    fs::create_dir_all(repo.join(".config/tm")).unwrap();
    fs::write(repo.join(".config/tm/scheme.toml"), text).unwrap();
}

fn new_task(scratch: &Scratch, dir: &Path, args: &[&str]) {
    let new = [&["create", "--type", "task", "--title", "t"][..], args].concat();
    let out = tm(scratch, dir, &new);
    assert!(out.status.success(), "{out:?}");
}

/// A repo whose Scheme has `area`, with TM-1 holding one and TM-2 not.
fn two_tasks(scratch: &Scratch) -> PathBuf {
    let (repo, store, _) = initialized(scratch);
    drop(store);
    repo_scheme(&repo, AREA);
    new_task(scratch, &repo, &["--set", "area=3"]);
    new_task(scratch, &repo, &[]);
    repo
}

fn candidate(scratch: &Scratch, text: &str) -> String {
    let path = scratch.0.join("candidate.toml");
    fs::write(&path, text).unwrap();
    path.display().to_string()
}

#[test]
fn a_candidate_file_lists_the_violations_it_adds_and_writes_nothing() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let file = candidate(&scratch, &todo_requires_area());

    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        format!(
            "{file} in place of the repo's Scheme file:\nTM: makes 1 Issue non-conforming\n  adds  todo requires area: TM-2\n"
        )
    );
    let shown = tm(&scratch, &repo, &["--json", "show", "TM-2"]);
    assert_eq!(data(&shown)["violations"], json!([]));

    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert_eq!(
        data(&out),
        json!({
            "change": { "file": file, "layer": "repo's" },
            "projects": [{
                "project": "TM",
                "adds": [{ "field": "area", "rule": "missing_for_status", "status": "todo", "issues": ["TM-2"] }],
                "mends": [],
                "dropped_fields": [],
                "removed_types": [],
                "removed_statuses": [],
                "made_non_conforming": ["TM-2"],
                "cycles": [],
                "link_types": [],
            }],
            "unchecked": 0,
        })
    );
}

#[test]
fn a_candidate_that_makes_held_links_a_cycle_names_it() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let defined = |readiness: &str| {
        format!(
            "[link_types.pairs]\noutward = \"pairs with\"\ninward = \"is paired with\"\nreadiness = \"{readiness}\"\n"
        )
    };
    fs::write(
        crate::support::workspace_dir(&scratch, &repo).join("scheme.toml"),
        defined("none"),
    )
    .unwrap();
    for _ in 0..2 {
        new_task(&scratch, &repo, &[]);
    }
    for (from, to) in [("TM-1", "TM-2"), ("TM-2", "TM-1")] {
        let out = tm(&scratch, &repo, &["link", from, "pairs", "with", to]);
        assert!(out.status.success(), "no readiness, so no cycle: {out:?}");
    }
    let file = candidate(&scratch, &defined("blocks"));
    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    let shown = text(&out.stdout);
    assert!(
        shown.contains("  holds back a cycle no Issue in it can leave: TM-1 -> TM-2 -> TM-1\n"),
        "{shown}"
    );
    assert_eq!(shown.matches("holds back a cycle").count(), 1, "{shown}");
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert_eq!(
        data(&out)["projects"][0]["cycles"],
        json!([["TM-1", "TM-2", "TM-1"]])
    );
    // A Link waiting for children closes a cycle through an Issue below its source.
    new_task(&scratch, &repo, &[]);
    new_task(&scratch, &repo, &["--parent", "TM-3"]);
    new_task(&scratch, &repo, &[]);
    for args in [
        &["link", "TM-3", "pairs", "with", "TM-5"][..],
        &["link", "TM-5", "blocks", "TM-4"],
    ] {
        assert!(tm(&scratch, &repo, args).status.success(), "{args:?}");
    }
    let below = candidate(&scratch, &defined("waits_for_children"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &below]);
    assert!(
        data(&out)["projects"][0]["cycles"]
            .as_array()
            .unwrap()
            .contains(&json!(["TM-4", "TM-5", "TM-4"])),
        "{out:?}"
    );
    let file = candidate(&scratch, &defined("blocks"));
    assert!(
        tm(&scratch, &repo, &["move", "TM-2", "done"])
            .status
            .success()
    );
    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert!(
        !text(&out.stdout).contains("holds back a cycle"),
        "a finished member holds nothing back: {out:?}"
    );
}

#[test]
fn a_candidates_cycle_runs_through_open_issues_and_only_a_new_one_is_named() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let defined = |readiness: &str| {
        format!(
            "[link_types.pairs]\noutward = \"pairs with\"\ninward = \"is paired with\"\nreadiness = \"{readiness}\"\n"
        )
    };
    let scheme = crate::support::workspace_dir(&scratch, &repo).join("scheme.toml");
    fs::write(&scheme, defined("none")).unwrap();
    for _ in 0..5 {
        new_task(&scratch, &repo, &[]);
    }
    for args in [
        &["link", "TM-1", "pairs", "with", "TM-2"][..],
        &["link", "TM-2", "blocks", "TM-3"],
        &["link", "TM-3", "blocks", "TM-1"],
        &["link", "TM-2", "blocks", "TM-4"],
        &["link", "TM-4", "blocks", "TM-5"],
        &["link", "TM-5", "blocks", "TM-1"],
        &["move", "TM-3", "done"],
    ] {
        assert!(tm(&scratch, &repo, args).status.success(), "{args:?}");
    }
    let file = candidate(&scratch, &defined("blocks"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert_eq!(
        data(&out)["projects"][0]["cycles"],
        json!([["TM-1", "TM-2", "TM-4", "TM-5", "TM-1"]]),
        "the shorter cycle through done TM-3 hides no open one: {out:?}"
    );
    fs::write(&scheme, defined("blocks")).unwrap();
    let file = candidate(&scratch, &defined("waits_for_children"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert_eq!(
        data(&out)["projects"][0]["cycles"],
        json!([]),
        "a cycle the Workspace already holds is not new: {out:?}"
    );
    fs::write(&scheme, defined("none")).unwrap();
    assert!(
        tm(&scratch, &repo, &["edit", "TM-4", "--set", "archived=true"])
            .status
            .success()
    );
    let file = candidate(&scratch, &defined("blocks"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert_eq!(
        data(&out)["projects"][0]["cycles"],
        json!([]),
        "an archived Issue holds nothing back: {out:?}"
    );
}

#[test]
fn a_candidates_cycle_is_named_through_a_done_parent_and_across_projects() {
    let scratch = Scratch::new();
    let (repo, mut store, _) = initialized(&scratch);
    store
        .create_project(&Actor::human("jace"), "TUI", "Terminal UI")
        .unwrap();
    drop(store);
    let path = repo.join(".config/tm.toml");
    let mut file = RepoFile::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    file.paths.push(PathProject {
        prefix: "tui".into(),
        project: "TUI".into(),
    });
    fs::write(&path, file.render()).unwrap();
    let tui = repo.join("tui");
    fs::create_dir_all(&tui).unwrap();
    let defined = |readiness: &str| {
        format!(
            "[link_types.pairs]\noutward = \"pairs with\"\ninward = \"is paired with\"\nreadiness = \"{readiness}\"\n"
        )
    };
    fs::write(
        crate::support::workspace_dir(&scratch, &repo).join("scheme.toml"),
        defined("none"),
    )
    .unwrap();
    new_task(&scratch, &repo, &[]);
    new_task(&scratch, &repo, &["--parent", "TM-1"]);
    new_task(&scratch, &repo, &[]);
    new_task(&scratch, &tui, &[]);
    for args in [
        &["link", "TM-1", "pairs", "with", "TM-3"][..],
        &["link", "TM-3", "blocks", "TM-2"],
        &["move", "TM-1", "done"],
        &["link", "TM-3", "pairs", "with", "TUI-1"],
        &["link", "TUI-1", "blocks", "TM-3"],
    ] {
        assert!(tm(&scratch, &repo, args).status.success(), "{args:?}");
    }
    let file = candidate(&scratch, &defined("waits_for_children"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    let cycles = &data(&out)["projects"][0]["cycles"];
    assert!(
        cycles
            .as_array()
            .unwrap()
            .contains(&json!(["TM-2", "TM-3", "TM-2"])),
        "a done parent still holds through its open child: {out:?}"
    );
    let file = candidate(&scratch, &defined("blocks"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert!(
        data(&out)["projects"][0]["cycles"]
            .as_array()
            .unwrap()
            .contains(&json!(["TM-3", "TUI-1", "TM-3"])),
        "{out:?}"
    );
}

#[test]
fn a_candidate_that_changes_a_link_types_readiness_names_what_it_holds_back() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let defined = |readiness: &str| {
        format!(
            "[link_types.holds_up]\noutward = \"holds up\"\ninward = \"is held up by\"\nreadiness = \"{readiness}\"\n"
        )
    };
    fs::write(
        crate::support::workspace_dir(&scratch, &repo).join("scheme.toml"),
        defined("blocks"),
    )
    .unwrap();
    for _ in 0..3 {
        new_task(&scratch, &repo, &[]);
    }
    for args in [["TM-1", "TM-2"], ["TM-1", "TM-3"]] {
        let out = tm(&scratch, &repo, &["link", args[0], "holds", "up", args[1]]);
        assert!(out.status.success(), "{out:?}");
    }
    assert!(
        tm(&scratch, &repo, &["move", "TM-3", "done"])
            .status
            .success()
    );

    for (candidate_text, line) in [
        (
            defined("none"),
            "  stops Link type holds_up holding back TM-2\n",
        ),
        (
            String::new(),
            "  stops Link type holds_up holding back TM-2\n",
        ),
        (
            defined("on_failure"),
            "  changes how Link type holds_up holds back TM-2, from blocks to on_failure\n",
        ),
    ] {
        let file = candidate(&scratch, &candidate_text);
        let out = tm(&scratch, &repo, &["scheme", "check", &file]);
        assert!(
            text(&out.stdout).ends_with(line),
            "{candidate_text}: {out:?}"
        );
    }
    let file = candidate(&scratch, &defined("none"));
    let out = tm(&scratch, &repo, &["--json", "scheme", "check", &file]);
    assert_eq!(
        data(&out)["projects"][0]["link_types"],
        json!([{ "type": "holds_up", "before": "blocks", "after": "none", "issues": ["TM-2"] }])
    );
}

#[test]
fn a_candidate_that_drops_a_field_names_the_issues_holding_it() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let file = candidate(&scratch, "[projects.TM]\n");

    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert_eq!(
        text(&out.stdout),
        format!(
            "{file} in place of the repo's Scheme file:\nTM: makes no Issue non-conforming\n  drops field area, which TM-1 holds\n"
        )
    );
}

#[test]
fn a_removed_type_is_named_even_for_an_issue_already_outside_its_workflow() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let file = candidate(&scratch, "[remove]\ntypes = [\"task\"]\n");

    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert_eq!(
        text(&out.stdout),
        format!(
            "{file} in place of the Workspace's Scheme file:\nTM: makes 2 Issues non-conforming\n  adds  its Status is not in its type's Workflow: TM-1, TM-2\n  removes type task, which TM-1, TM-2 are\n"
        )
    );

    let moved = tm(&scratch, &repo, &["move", "TM-2", "in_progress"]);
    assert!(moved.status.success(), "{moved:?}");
    repo_scheme(
        &repo,
        &format!("{AREA}{}", workflow("TM", "", "in_progress")),
    );
    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert_eq!(
        text(&out.stdout),
        format!(
            "{file} in place of the Workspace's Scheme file:\nTM: makes 1 Issue non-conforming\n  adds  its Status is not in its type's Workflow: TM-1\n  removes type task, which TM-1, TM-2 are\n"
        )
    );
}

#[test]
fn a_status_taken_out_of_a_workflow_names_the_issues_in_it() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let moved = tm(&scratch, &repo, &["move", "TM-2", "in_progress"]);
    assert!(moved.status.success(), "{moved:?}");
    let file = candidate(
        &scratch,
        &format!("{AREA}{}", workflow("TM", "", "in_progress")),
    );

    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert_eq!(
        text(&out.stdout),
        format!(
            "{file} in place of the repo's Scheme file:\nTM: makes 1 Issue non-conforming\n  adds  its Status is not in its type's Workflow: TM-2\n  takes status in_progress out of its Workflow, which TM-2 is in\n"
        )
    );
}

#[test]
fn each_project_is_judged_by_its_own_scheme() {
    let scratch = Scratch::new();
    let (repo, mut store, _) = initialized(&scratch);
    store
        .create_project(&Actor::human("jace"), "TUI", "Terminal UI")
        .unwrap();
    drop(store);
    let path = repo.join(".config/tm.toml");
    let mut file = RepoFile::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    file.paths.push(PathProject {
        prefix: "tui".into(),
        project: "TUI".into(),
    });
    fs::write(&path, file.render()).unwrap();
    let tui = repo.join("tui");
    fs::create_dir_all(&tui).unwrap();
    new_task(&scratch, &repo, &[]);
    new_task(&scratch, &tui, &[]);
    let tui_area = "[projects.TUI.fields.area]\ntype = \"number\"\n";
    let file = candidate(
        &scratch,
        &format!("{tui_area}{}", workflow("TUI", "\"area\"", "")),
    );

    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert_eq!(
        text(&out.stdout),
        format!(
            "{file} in place of the repo's Scheme file:\nTM: no Issue changes\nTUI: makes 1 Issue non-conforming\n  adds  todo requires area: TUI-1\n"
        )
    );
}

/// A child is judged by its own Project's Scheme, whatever its parent's says.
#[test]
fn a_candidate_that_limits_parents_lists_the_children_it_breaks() {
    let scratch = Scratch::new();
    let (repo, mut store, _) = initialized(&scratch);
    store
        .create_project(&Actor::human("jace"), "TUI", "Terminal UI")
        .unwrap();
    drop(store);
    let path = repo.join(".config/tm.toml");
    let mut file = RepoFile::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    file.paths.push(PathProject {
        prefix: "tui".into(),
        project: "TUI".into(),
    });
    fs::write(&path, file.render()).unwrap();
    let tui = repo.join("tui");
    fs::create_dir_all(&tui).unwrap();
    new_task(&scratch, &repo, &[]);
    new_task(&scratch, &repo, &["--parent", "TM-1"]);
    new_task(&scratch, &tui, &["--parent", "TM-1"]);
    let limits = |project: &str| {
        format!(
            "[projects.{project}.types.task]\nlabel = \"Task\"\nworkflow = \"default\"\nparents = [\"epic\"]\n"
        )
    };
    let broken = "makes 1 Issue non-conforming\n  adds  type task may not be under type task";
    for (project, says) in [
        ("TM", format!("TM: {broken}: TM-2\nTUI: no Issue changes\n")),
        (
            "TUI",
            format!("TM: no Issue changes\nTUI: {broken}: TUI-1\n"),
        ),
    ] {
        let file = candidate(&scratch, &limits(project));
        let out = text(&tm(&scratch, &repo, &["scheme", "check", &file]).stdout);
        assert!(out.ends_with(&says), "{out}");
        repo_scheme(&repo, &limits(project));
        let out = text(&tm(&scratch, &repo, &["doctor"]).stdout);
        let child = if project == "TM" { "TM-2" } else { "TUI-1" };
        let listed = format!("{project}  type task may not be under type task: {child}\n");
        assert_eq!(out.matches("may not be under").count(), 1, "{out}");
        assert!(out.contains(&listed), "{out}");
        fs::remove_file(repo.join(".config/tm/scheme.toml")).unwrap();
    }
}

#[test]
fn against_a_commit_compares_its_repo_scheme_with_the_working_trees() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(&repo, &todo_requires_area());
    git(&scratch, &repo, &["add", "--all"]);
    git(
        &scratch,
        &repo,
        &["commit", "--quiet", "-m", "todo requires area"],
    );
    repo_scheme(&repo, AREA);

    let out = tm(&scratch, &repo, &["scheme", "check", "--against", "HEAD"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "the repo's Scheme file at HEAD, then as the working tree holds it:\nTM: makes no Issue non-conforming\n  mends  todo requires area: TM-2\n"
    );

    let out = tm(&scratch, &repo, &["scheme", "check", "--against", "nope"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stderr), "tm: git knows no commit nope\n");
}

#[test]
fn against_a_commit_with_tables_for_a_project_since_unmapped_compares() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let file = repo.join(".config/tm.toml");
    let mapped = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        format!("{mapped}\n[[paths]]\nprefix = \"tui\"\nproject = \"TUI\"\n"),
    )
    .unwrap();
    repo_scheme(&repo, "[projects.TUI.fields.size]\ntype = \"number\"\n");
    git(&scratch, &repo, &["add", "--all"]);
    git(&scratch, &repo, &["commit", "--quiet", "-m", "map TUI"]);
    fs::write(&file, mapped).unwrap();
    fs::remove_file(repo.join(".config/tm/scheme.toml")).unwrap();

    let out = tm(&scratch, &repo, &["scheme", "check", "--against", "HEAD"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "the repo's Scheme file at HEAD, then as the working tree holds it:\nTM: no Issue changes\n"
    );
}

#[test]
fn against_a_commit_without_the_repo_scheme_file_compares_with_none() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(&repo, &todo_requires_area());

    let out = tm(&scratch, &repo, &["scheme", "check", "--against", "HEAD"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "the repo's Scheme file at HEAD, then as the working tree holds it:\nTM: makes 1 Issue non-conforming\n  adds  todo requires area: TM-2\n"
    );
}

#[test]
fn against_a_commit_holding_no_regular_utf8_scheme_file_is_refused() {
    // Each builds `.config/tm` as the commit holds it.
    type Commit = fn(&Path);
    let cases: [(&str, &str, Commit); 5] = [
        (
            ".config/tm/SCHEME.TOML",
            "another case of .config/tm/scheme.toml",
            |tm| {
                fs::create_dir_all(tm).unwrap();
                fs::write(tm.join("SCHEME.TOML"), AREA).unwrap();
            },
        ),
        (".config/tm/scheme.toml", "a directory", |tm| {
            fs::create_dir_all(tm.join("scheme.toml")).unwrap();
            fs::write(tm.join("scheme.toml/x"), "").unwrap();
        }),
        (".config/tm/scheme.toml", "a symbolic link", |tm| {
            fs::create_dir_all(tm).unwrap();
            std::os::unix::fs::symlink("real.toml", tm.join("scheme.toml")).unwrap();
        }),
        (".config/tm/scheme.toml", "not UTF-8 text", |tm| {
            fs::create_dir_all(tm).unwrap();
            fs::write(tm.join("scheme.toml"), b"# \xff\n[projects.TM]\n").unwrap();
        }),
        (".config/tm", "a symbolic link", |tm| {
            let real = tm.with_file_name("real");
            fs::create_dir_all(&real).unwrap();
            fs::write(real.join("scheme.toml"), AREA).unwrap();
            std::os::unix::fs::symlink("real", tm).unwrap();
        }),
    ];
    for (part, what, commit) in cases {
        let scratch = Scratch::new();
        let repo = two_tasks(&scratch);
        let tm_dir = repo.join(".config/tm");
        fs::remove_dir_all(&tm_dir).unwrap();
        commit(&tm_dir);
        git(&scratch, &repo, &["add", "--all"]);
        git(&scratch, &repo, &["commit", "--quiet", "-m", what]);
        let _ = fs::remove_file(&tm_dir).or_else(|_| fs::remove_dir_all(&tm_dir));
        repo_scheme(&repo, AREA);

        let out = tm(&scratch, &repo, &["scheme", "check", "--against", "HEAD"]);
        assert!(!out.status.success(), "{part} {what}: {out:?}");
        assert_eq!(
            text(&out.stderr),
            format!("tm: HEAD:./{part} is {what} at that commit, not a Scheme file\n"),
        );
    }
}

#[test]
fn a_candidate_that_does_not_parse_names_its_file_and_line() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let file = candidate(&scratch, "[fields.x]\ntype = \"nope\"\n");

    let out = tm(&scratch, &repo, &["scheme", "check", &file]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains(&format!("{file}:2")), "{out:?}");
}

/// A Project's `area` field, or the Workspace's `size`, of type `kind`.
fn area(kind: &str) -> String {
    format!("[projects.TM.fields.area]\ntype = \"{kind}\"\n")
}

fn size(kind: &str) -> String {
    format!("[fields.size]\ntype = \"{kind}\"\n")
}

fn workspace_file(scratch: &Scratch, repo: &Path) -> PathBuf {
    let file = fs::read_to_string(repo.join(".config/tm.toml")).unwrap();
    let id = RepoFile::parse(&file).unwrap().workspace;
    Workspace::at(&scratch.home(), id).dir.join("scheme.toml")
}

const BOGUS: &str = ":2: \"bogus\" is not a field type; one of:";

/// What a field of type bogus is refused with.
fn message() -> String {
    let source = Source {
        path: Path::new("x"),
        text: &size("bogus"),
    };
    resolve_all(Some(source), None, &[]).unwrap_err().message
}

fn fix_names_the_check(out: &Output) {
    let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"], "invalid_scheme", "{error}");
    assert_eq!(error["fix"], "tm scheme check '<file>'", "{error}");
}

#[test]
fn a_repair_is_judged_against_the_scheme_without_the_broken_file() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let live = repo.join(".config/tm/scheme.toml");
    repo_scheme(&repo, &area("bogus"));
    let listed = tm(&scratch, &repo, &["list"]);
    let said = text(&listed.stderr);
    assert!(
        said.ends_with("  fix: tm scheme check '<file>'\n"),
        "{said}"
    );

    // Requires a field, so the repair is seen to be judged.
    let fix = candidate(&scratch, &todo_requires_area());
    let out = tm(&scratch, &repo, &["scheme", "check", &fix]);
    assert!(out.status.success(), "{out:?}");
    let said = text(&out.stdout);
    let (head, rest) = said.split_once("so this compares with ").unwrap();
    assert!(
        head.starts_with(&format!("{fix} in place of the repo's Scheme file:\n")),
        "{said}"
    );
    assert!(head.contains(&format!("scheme.toml{BOGUS}")), "{said}");
    assert_eq!(
        rest,
        "the Scheme without .config/tm/scheme.toml:\nTM: makes 1 Issue non-conforming\n  adds  todo requires area: TM-2\n"
    );
    assert_eq!(fs::read_to_string(&live).unwrap(), area("bogus"));

    let doc = tm(&scratch, &repo, &["--json", "scheme", "check", &fix]);
    let data = data(&doc);
    let broken = json!({ "path": live.to_str().unwrap(), "line": 2, "message": message() });
    assert_eq!(data["broken"], broken);
    assert_eq!(data["compared_with"], "without_it");
    assert_eq!(data.get("repair_next"), None, "{data}");

    // One with no tables takes the broken file's place.
    let empty = candidate(&scratch, "# nothing yet\n");
    let said = text(&tm(&scratch, &repo, &["scheme", "check", &empty]).stdout);
    assert!(
        said.contains(" in place of the repo's Scheme file:\n"),
        "{said}"
    );
}

#[test]
fn a_repairs_own_fault_is_the_one_reported() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(&repo, &area("bogus"));
    for (text_of, says) in [
        (area("bogus"), BOGUS),
        // Its layer cannot be told, which must not hide the slip.
        (
            "[projects.TM.fields.area\ntype = \"number\"\n".to_owned(),
            ":1: unclosed table",
        ),
        (size("bogus"), BOGUS),
    ] {
        let file = candidate(&scratch, &text_of);
        let out = tm(&scratch, &repo, &["scheme", "check", &file]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let said = text(&out.stderr);
        assert!(said.starts_with(&format!("tm: {file}{says}")), "{said}");
    }
}

#[test]
fn with_both_files_broken_the_workspaces_is_repaired_first() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let workspace = workspace_file(&scratch, &repo);
    repo_scheme(&repo, &area("bogus"));
    fs::write(&workspace, size("bogus")).unwrap();
    let check = |text_of: &str| {
        let file = candidate(&scratch, text_of);
        tm(&scratch, &repo, &["--json", "scheme", "check", &file])
    };
    let judged = data(&check(&size("number")));
    assert_eq!(judged["compared_with"], "built_in", "{judged}");
    assert_eq!(judged["change"]["layer"], "Workspace's", "{judged}");
    let live = repo.join(".config/tm/scheme.toml");
    for (key, path) in [("broken", &workspace), ("repair_next", &live)] {
        let fault = json!({ "path": path.to_str().unwrap(), "line": 2, "message": message() });
        assert_eq!(judged[key], fault, "{key}");
    }
    // One with no tables takes the place of the file to repair first.
    let empty = data(&check("# nothing yet\n"));
    assert_eq!(empty["change"]["layer"], "Workspace's", "{empty}");
    let file = candidate(&scratch, &size("number"));
    let said = text(&tm(&scratch, &repo, &["scheme", "check", &file]).stdout);
    assert!(
        said.contains(
            "so this judges without the repo's file; if yours removed what it needs, put that back, else repair it next\n"
        ),
        "{said}"
    );

    // The repo's file builds on the Workspace's, so it waits, whether that is
    // the only one broken or not.
    for repo_kind in ["bogus", "number"] {
        repo_scheme(&repo, &area(repo_kind));
        let refused = check(&area("number"));
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let error: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(error["path"], workspace.to_str().unwrap(), "{error}");
        fix_names_the_check(&refused);
        let message = error["message"].as_str().unwrap();
        assert!(message.ends_with("; repair that file first"), "{error}");
    }
}

/// The repo's file uses a type the Workspace's stopped defining.
#[test]
fn a_workspace_change_that_repairs_the_repos_file_is_judged() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(
        &repo,
        "[projects.TM.types.task]\nworkflow = \"default\"\nparents = [\"saga\"]\n",
    );
    let refused = candidate(&scratch, &size("number"));
    let out = tm(&scratch, &repo, &["scheme", "check", &refused]);
    assert!(
        text(&out.stderr).contains("; repair that file first"),
        "{out:?}"
    );
    let mends = candidate(&scratch, "[types.saga]\nworkflow = \"default\"\n");
    let out = tm(&scratch, &repo, &["scheme", "check", &mends]);
    assert!(out.status.success(), "{out:?}");
    let said = text(&out.stdout);
    assert!(
        said.contains(" in place of the Workspace's Scheme file:\n"),
        "{said}"
    );
    assert!(
        said.ends_with(".config/tm/scheme.toml:\nTM: no Issue changes\n"),
        "{said}"
    );
}

#[test]
fn a_file_broken_at_a_commit_compares_without_it_and_a_broken_working_tree_is_refused() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(&repo, &area("bogus"));
    git(&scratch, &repo, &["add", "--all"]);
    git(&scratch, &repo, &["commit", "--quiet", "-m", "a slip"]);
    let against = || tm(&scratch, &repo, &["scheme", "check", "--against", "HEAD"]);
    let refused = against();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let said = text(&refused.stderr);
    assert!(said.contains(BOGUS), "{said}");
    assert!(
        said.ends_with("  fix: tm scheme check '<file>'\n"),
        "{said}"
    );

    repo_scheme(&repo, &todo_requires_area());
    let out = against();
    assert!(out.status.success(), "{out:?}");
    let said = text(&out.stdout);
    assert!(said.contains(&format!("HEAD:./.config/tm/scheme.toml{BOGUS}")));
    let json = tm(
        &scratch,
        &repo,
        &["--json", "scheme", "check", "--against", "HEAD"],
    );
    assert_eq!(data(&json)["compared_with"], "without_it");
    assert_eq!(data(&json)["broken"]["line"], 2);
    assert!(
        said.ends_with(
            "so this compares with the Scheme without .config/tm/scheme.toml:\nTM: makes 1 Issue non-conforming\n  adds  todo requires area: TM-2\n"
        ),
        "{said}"
    );
}

#[test]
fn a_file_that_cannot_be_read_is_repaired_like_one_that_does_not_parse() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let live = repo.join(".config/tm/scheme.toml");
    let workspace = workspace_file(&scratch, &repo);
    fs::write(&live, b"# \xff\n").unwrap();
    let check = |text_of: &str| {
        let file = candidate(&scratch, text_of);
        tm(&scratch, &repo, &["--json", "scheme", "check", &file])
    };
    let judged = data(&check(&todo_requires_area()));
    assert_eq!(judged["compared_with"], "without_it", "{judged}");
    let why = judged["broken"]["message"].as_str().unwrap();
    assert!(why.starts_with("cannot be read"), "{judged}");
    let broken = &judged["projects"][0]["made_non_conforming"];
    assert_eq!(broken, &json!(["TM-2"]));

    // Nothing says what the Workspace's change does to a file no one can read.
    let refused = check(&size("number"));
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    fix_names_the_check(&refused);

    fs::write(&workspace, size("bogus")).unwrap();
    let judged = data(&check(&size("number")));
    for (key, path) in [("broken", &workspace), ("repair_next", &live)] {
        assert_eq!(judged[key]["path"], path.to_str().unwrap(), "{judged}");
    }

    // A repo file using a type the Workspace's defined is not to blame.
    fs::write(&workspace, b"# \xff\n").unwrap();
    let uses = "[projects.TM.types.task]\nworkflow = \"default\"\nparents = [\"saga\"]\n";
    for repo_file in [uses, "# \n"] {
        fs::write(&live, repo_file).unwrap();
        let refused = check(uses);
        fix_names_the_check(&refused);
        let error: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(error["path"], workspace.to_str().unwrap(), "{error}");
    }
    let judged = data(&check(&size("number")));
    assert_eq!(judged["broken"]["path"], workspace.to_str().unwrap());
}

/// Its own Statuses say what is finished, not the built-in Scheme's, which is
/// what Issues are read by past a broken file.
#[test]
fn a_repair_is_judged_by_its_own_finished_statuses() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let workspace = workspace_file(&scratch, &repo);
    let pairs = |readiness: &str| {
        format!(
            "[link_types.pairs]\noutward = \"pairs with\"\ninward = \"is paired with\"\nreadiness = \"{readiness}\"\n"
        )
    };
    fs::write(&workspace, pairs("none")).unwrap();
    repo_scheme(
        &repo,
        "[projects.TM.workflows.default]\nstart = \"todo\"\nstatuses = [\n  { id = \"todo\", category = \"todo\" },\n  { id = \"done\", category = \"active\" },\n  { id = \"released\", category = \"done\" },\n]\n",
    );
    for _ in 0..4 {
        new_task(&scratch, &repo, &[]);
    }
    for args in [
        ["link", "TM-1", "pairs", "with", "TM-2"],
        ["link", "TM-2", "pairs", "with", "TM-1"],
        ["link", "TM-3", "pairs", "with", "TM-4"],
    ] {
        assert!(tm(&scratch, &repo, &args).status.success(), "{args:?}");
    }
    for (key, status) in [("TM-1", "done"), ("TM-2", "done"), ("TM-4", "released")] {
        let out = tm(&scratch, &repo, &["move", key, status]);
        assert!(out.status.success(), "{out:?}");
    }
    let file = candidate(&scratch, &pairs("blocks"));
    let check = || text(&tm(&scratch, &repo, &["scheme", "check", &file]).stdout);
    let says = "  makes Link type pairs hold back TM-1, TM-2\n  holds back a cycle no Issue in it can leave: TM-1 -> TM-2 -> TM-1\n";
    assert!(check().ends_with(says), "{}", check());
    fs::write(&workspace, "[link_types.pairs\n").unwrap();
    assert!(check().ends_with(says), "{}", check());
}

#[test]
fn a_workspace_change_that_breaks_the_repos_file_is_named() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(
        &repo,
        "[projects.TM.types.task]\nworkflow = \"default\"\nparents = [\"epic\"]\n",
    );
    let workspace = workspace_file(&scratch, &repo);
    let file = candidate(&scratch, "[remove]\ntypes = [\"epic\"]\n");
    for live in ["", &size("bogus")] {
        fs::write(&workspace, live).unwrap();
        let out = tm(&scratch, &repo, &["scheme", "check", &file]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let said = text(&out.stderr);
        let ends = format!("; {file} removes what that file needs\n");
        assert!(said.contains(".config/tm/scheme.toml:3:"), "{said}");
        assert!(said.ends_with(&ends), "{said}");
    }
}

#[test]
fn every_command_a_broken_file_stops_names_the_check() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let records = scratch.0.join("records.jsonl");
    let out = tm(&scratch, &repo, &["export", "--records"]);
    fs::write(&records, &out.stdout).unwrap();
    repo_scheme(&repo, &area("bogus"));
    let records = records.to_str().unwrap();
    for args in [
        &["--json", "list"][..],
        &["--json", "create", "--type", "task", "--title", "t"],
        &["--json", "scheme", "show"],
        &["--json", "import", "--records", "--dry-run", records],
    ] {
        fix_names_the_check(&tm(&scratch, &repo, args));
    }
    let doctor = text(&tm(&scratch, &repo, &["doctor"]).stdout);
    assert!(
        doctor.contains("\n  tm scheme check FILE judges a repair of it\n"),
        "{doctor}"
    );
}

#[test]
fn a_check_keeps_the_stores_warnings_whether_it_judges_or_not() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    let mapped = repo.join(".config/tm.toml");
    let file = fs::read_to_string(&mapped).unwrap();
    let unheld = format!("{file}\n[[paths]]\nprefix = \"new\"\nproject = \"NEW\"\n");
    fs::write(&mapped, unheld).unwrap();
    repo_scheme(&repo, "[projects.NEW.fields.size]\ntype = \"number\"\n");
    let good = candidate(&scratch, &size("number"));
    for file in [good.as_str(), "missing.toml"] {
        let out = tm(&scratch, &repo, &["scheme", "check", file]);
        let warned = text(&out.stderr);
        assert!(
            warned.contains("Scheme tables for Project NEW"),
            "{file}: {warned}"
        );
    }
}

#[test]
fn an_older_scheme_a_partial_clone_left_out_is_fetched() {
    let scratch = Scratch::new();
    let repo = two_tasks(&scratch);
    repo_scheme(&repo, AREA);
    git(&scratch, &repo, &["add", "--all"]);
    git(&scratch, &repo, &["commit", "--quiet", "-m", "scheme"]);
    git(
        &scratch,
        &repo,
        &["config", "uploadpack.allowFilter", "true"],
    );
    let partial = repo.with_file_name("partial");
    let to = partial.to_str().unwrap();
    let clone = ["clone", "--quiet", "--no-checkout", "--no-local"];
    let clone = [&clone[..], &["--filter=blob:none", ".", to]].concat();
    git(&scratch, &repo, &clone);
    repo_scheme(&partial, AREA);
    let config = ".config/tm.toml";
    fs::copy(repo.join(config), partial.join(config)).unwrap();
    let check = ["scheme", "check", "--against", "HEAD"];
    let out = tm(&scratch, &partial, &check);
    assert!(out.status.success(), "{out:?}");
}
