//! `tm show KEY --dev`: the branches and commits that name an Issue.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tm_core::Actor;

use crate::scan::{commit, commit_at};
use crate::support::{Scratch, git, initialized, text, tm};

fn dev(scratch: &Scratch, repo: &Path, key: &str) -> (Value, String) {
    let out = tm(scratch, repo, &["--json", "show", key, "--dev"]);
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    (doc["data"]["dev"].clone(), doc["warnings"].to_string())
}

fn ids(dev: &Value) -> Vec<&str> {
    let commits = dev["commits"].as_array().unwrap();
    commits
        .iter()
        .map(|c| c["commit"].as_str().unwrap())
        .collect()
}

#[test]
fn an_issues_branches_and_commits_are_listed_and_similar_keys_are_not() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    for title in ["one", "two"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    let run = |args: &[&str]| git(&scratch, &repo, args);
    let refs = commit(&scratch, &repo, "test: first", "refs: tm-1");
    let body = "Refs TM-2\nCloses TM-2, TM-1.";
    let closes = commit(&scratch, &repo, "feat: one (#7)", body);
    commit(&scratch, &repo, "fix: other", "Closes TM-11\nSee TM-1");
    for other in ["tm-11-x", "atm-1", "tm-1a", "tm/1"] {
        run(&["branch", other]);
    }
    run(&["switch", "--quiet", "-c", "feat/tm-1-one"]);
    let ahead = commit(&scratch, &repo, "wip", "Refs TM-1");
    commit(&scratch, &repo, "chore: unnamed", "");
    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    run(&["clone", "--quiet", "--bare", ".", remote]);
    run(&["remote", "add", "origin", remote]);
    run(&["fetch", "--quiet", "origin"]);
    run(&["remote", "set-head", "origin", "main"]);

    let (found, warnings) = dev(&scratch, &repo, "TM-1");
    assert_eq!(warnings, "[]");
    assert_eq!(found["default_branch"], "origin/main");
    let named = json!(["feat/tm-1-one", "origin/feat/tm-1-one"]);
    assert_eq!(found["branches"], named);
    assert_eq!(ids(&found), [&ahead, &closes, &refs], "newest first");
    let commits = &found["commits"];
    assert_eq!(commits[0]["merged"], false);
    let at = commits[1]["at_ms"].as_i64().unwrap();
    let expected = json!({
        "commit": closes, "at_ms": at, "subject": "feat: one (#7)", "pr": 7,
        "closes": true, "merged": true,
    });
    assert_eq!(commits[1], expected);
    assert_eq!(commits[2]["closes"], false);

    let out = tm(&scratch, &repo, &["show", "TM-1", "--dev"]);
    let said = text(&out.stdout);
    assert!(
        said.contains("Branches (2):\n  feat/tm-1-one\n  origin/"),
        "{said}"
    );
    assert!(
        said.contains("  refs    wip  (not on origin/main)\n"),
        "{said}"
    );
    assert!(said.ends_with("  refs    test: first\n"), "{said}");
    let out = tm(&scratch, &repo, &["show", "TM-2", "--dev"]);
    let said = text(&out.stdout);
    assert!(
        said.contains("none here is named for TM-2\nCommits (1):\n"),
        "{said}"
    );
    let plain = tm(&scratch, &repo, &["--json", "show", "TM-1"]);
    let plain: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(plain["data"].get("dev"), None, "only when asked");
}

#[test]
fn old_keys_and_imported_ids_name_an_issue_and_older_commits_do_not() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let made = store.project_created_ms(project).unwrap().unwrap();
    commit_at(&scratch, &repo, made / 1000 - 60, "Closes TM-1");
    let file = scratch.0.join("records.jsonl");
    let record = json!({
        "_type": "issue", "source": "beads:tm-3", "project": "TM", "type": "task",
        "title": "imported", "status": "todo",
    });
    fs::write(&file, record.to_string()).unwrap();
    let import = ["import", "--records", file.to_str().unwrap()];
    let imported = tm(&scratch, &repo, &import);
    assert!(imported.status.success(), "{imported:?}");
    for title in ["two", "three"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    git(&scratch, &repo, &["branch", "fix/tm-3-old-id"]);
    let by_id = commit(&scratch, &repo, "fix: id", "Closes tm-3");
    let by_key = commit(&scratch, &repo, "fix: key", "Refs TM-1");
    let renamed = store.rename_project(&jace, project, Some("NEW"), None);
    renamed.unwrap();
    let by_new = commit(&scratch, &repo, "fix: new", "Refs NEW-1");

    let (found, _) = dev(&scratch, &repo, "NEW-1");
    assert_eq!(ids(&found), [&by_new, &by_key, &by_id]);
    assert_eq!(found["branches"], json!(["fix/tm-3-old-id"]));
    let (third, _) = dev(&scratch, &repo, "NEW-3");
    assert_eq!(ids(&third), [""; 0], "beads' tm-3 is not TM-3");
}

#[test]
fn a_repo_that_cannot_be_read_whole_is_said_so() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    store.create_issue(&jace, project, "task", "one").unwrap();
    commit(&scratch, &repo, "fix: a", "Refs TM-1");
    commit(&scratch, &repo, "fix: b", "Refs TM-1");

    let head = text(&git(&scratch, &repo, &["rev-parse", "HEAD"]).stdout);
    fs::write(repo.join(".git/shallow"), head).unwrap();
    let (found, warned) = dev(&scratch, &repo, "TM-1");
    assert_eq!(ids(&found).len(), 1);
    assert!(warned.contains("this clone is shallow"), "{warned}");
    fs::remove_file(repo.join(".git/shallow")).unwrap();

    git(&scratch, &repo, &["branch", "-m", "main", "tm-1-only"]);
    let (found, warned) = dev(&scratch, &repo, "TM-1");
    assert_eq!(found["default_branch"], Value::Null);
    assert_eq!(ids(&found).len(), 2, "those on its branch");
    assert!(
        warned.contains("no merged commits are listed: "),
        "{warned}"
    );

    fs::write(repo.join(".git/HEAD"), "damaged").unwrap();
    let (found, warned) = dev(&scratch, &repo, "TM-1");
    assert_eq!(found, Value::Null, "not none");
    let unread = "the branches and commits were not read: git rev-parse failed";
    assert!(warned.contains(unread), "{warned}");
}
