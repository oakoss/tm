//! `tm show KEY --dev`: the branches and commits that name an Issue.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tm_core::Actor;

use crate::scan::{commit, commit_at};
use crate::support::{Scratch, git, initialized, text, tm, wait_until};

fn dev(scratch: &Scratch, repo: &Path, key: &str) -> (Value, String) {
    let out = tm(scratch, repo, &["--json", "show", key, "--dev"]);
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    (doc["data"]["dev"].clone(), doc["warnings"].to_string())
}

fn said(scratch: &Scratch, repo: &Path, key: &str) -> String {
    text(&tm(scratch, repo, &["show", key, "--dev"]).stdout)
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
    for title in ["one", "two", "three"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    let run = |args: &[&str]| git(&scratch, &repo, args);
    // Ahead of the clock, so each commit has a time of its own.
    let at = store.project_created_ms(project).unwrap().unwrap() / 1000 + 100;
    let refs = commit_at(&scratch, &repo, at, "  refs: tm-1");
    let closes = commit_at(&scratch, &repo, at + 1, "Refs TM-2\nCloses TM-2, TM-1.");
    commit(&scratch, &repo, "fix: other", "Closes TM-11\nSee TM-1");
    for other in ["tm-11-x", "atm-1", "tm-1a", "tm/1"] {
        run(&["branch", other]);
    }
    let start = text(&run(&["rev-parse", "HEAD"]).stdout);
    run(&["switch", "--quiet", "-c", "feat/tm-1-one"]);
    let ahead = commit_at(&scratch, &repo, at + 2, "Refs TM-1");
    commit(&scratch, &repo, "chore: unnamed", "");
    run(&[
        "switch",
        "--quiet",
        "-c",
        "b_long-tm-3-TM-1_x",
        start.trim(),
    ]);
    let second = commit_at(&scratch, &repo, at + 3, "Refs TM-1");
    run(&["switch", "--quiet", "main"]);
    let latest = commit_at(&scratch, &repo, at + 4, "Refs TM-1");
    let red = commit(&scratch, &repo, "feat: \u{1b}[31mred (#7)", "Closes TM-3");
    // The remote is named like a Key, which its branches are not.
    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    run(&["clone", "--quiet", "--bare", ".", remote]);
    run(&["remote", "add", "tm-2", remote]);
    run(&["fetch", "--quiet", "tm-2"]);
    run(&["branch", "--set-upstream-to", "tm-2/main"]);

    let (found, warnings) = dev(&scratch, &repo, "TM-1");
    assert_eq!(warnings, "[]");
    assert_eq!(found["default_branch"], "tm-2/main");
    assert_eq!(found["partial"], false);
    let named = json!([
        "b_long-tm-3-TM-1_x",
        "feat/tm-1-one",
        "tm-2/b_long-tm-3-TM-1_x",
        "tm-2/feat/tm-1-one",
    ]);
    assert_eq!(found["branches"], named);
    let newest_first = [&latest, &second, &ahead, &closes, &refs];
    assert_eq!(ids(&found), newest_first, "merged or not");
    let commits = &found["commits"];
    assert_eq!(commits[1]["merged"], false);
    let expected = json!({
        "commit": closes, "at_ms": (at + 1) * 1000, "subject": "chore: dated",
        "pr": null, "closes": true, "merged": true, "ships": null,
    });
    assert_eq!(commits[3], expected);
    assert_eq!(commits[4]["closes"], false);
    let (two, _) = dev(&scratch, &repo, "TM-2");
    assert_eq!(two["branches"], json!([]), "a remote's name is no branch's");
    assert_eq!(dev(&scratch, &repo, "TM-3").0["commits"][0]["pr"], 7);

    let one = said(&scratch, &repo, "TM-1");
    assert!(one.contains("Branches (4):\n  b_long"), "{one}");
    assert!(one.contains("\nCommits (5):\n"), "{one}");
    let unmerged = format!("\n  {}  ", &second[..7]);
    let line = one.split_once(&unmerged).unwrap().1.lines().next();
    let line = line.unwrap();
    assert!(line.starts_with("20"), "its date: {line}");
    let ending = "  refs    chore: dated  (not on tm-2/main)";
    assert!(line.ends_with(ending), "{line}");
    assert!(one.contains("  closes  chore: dated\n"), "{one}");
    let two = said(&scratch, &repo, "TM-2");
    assert!(two.contains("none here is named for it\n"), "{two}");
    let three = said(&scratch, &repo, "TM-3");
    let shown = three.split_once(&red[..7]).unwrap().1;
    assert!(shown.contains("red (#7)"), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
    let plain = tm(&scratch, &repo, &["--json", "show", "TM-1"]);
    let plain: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(plain["data"].get("dev"), None, "only when asked");
}

#[test]
fn old_keys_and_imported_ids_name_an_issue_and_older_commits_do_not() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let made = store.project_created_ms(project).unwrap().unwrap() / 1000;
    commit_at(&scratch, &repo, made - 60, "Closes TM-1");
    commit_at(&scratch, &repo, made, "Closes TM-1");
    wait_until((made + 1) * 1000);
    let file = scratch.0.join("records.jsonl");
    let record = |source: &str| {
        json!({
            "_type": "issue", "source": source, "project": "TM", "type": "task",
            "title": "imported", "status": "todo",
        })
        .to_string()
    };
    let records = ["beads:tm-4", "beads:tm-9", "jira:tm-9"].map(record);
    fs::write(&file, records.join("\n")).unwrap();
    let import = ["import", "--records", file.to_str().unwrap()];
    let imported = tm(&scratch, &repo, &import);
    assert!(imported.status.success(), "{imported:?}");
    store.create_issue(&jace, project, "task", "four").unwrap();
    git(&scratch, &repo, &["branch", "fix/tm-4-old-id"]);
    let both = commit(&scratch, &repo, "fix: id", "Closes tm-4\nRefs tm-9");
    let fourth = commit(&scratch, &repo, "fix: four", "Closes TM-4");
    let by_key = commit(&scratch, &repo, "fix: key", "Refs TM-1");
    let renamed = store.rename_project(&jace, project, Some("NEW"), None);
    renamed.unwrap();
    let by_new = commit(&scratch, &repo, "fix: new", "Refs NEW-1");

    let (found, _) = dev(&scratch, &repo, "NEW-1");
    let mut listed = ids(&found);
    let mut expected = [&by_new, &by_key, &both].map(String::as_str);
    listed.sort_unstable();
    expected.sort_unstable();
    assert_eq!(listed, expected);
    assert_eq!(found["branches"], json!(["fix/tm-4-old-id"]));
    let (four, _) = dev(&scratch, &repo, "NEW-4");
    assert_eq!(ids(&four), [&fourth], "beads' tm-4 is not TM-4");
    for shared in ["NEW-2", "NEW-3"] {
        let (found, _) = dev(&scratch, &repo, shared);
        assert_eq!(ids(&found), [""; 0], "tm-9 names two");
    }
}

#[test]
fn a_repo_that_cannot_be_read_whole_is_said_so_and_never_none() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    for title in ["one", "two", "three"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    let merged = commit(&scratch, &repo, "fix: a", "Refs TM-2");
    commit(&scratch, &repo, "Closes TM-3", "");
    commit(&scratch, &repo, "Closes TM-1", "Refs TM-1");
    let partial = "none found, but not everything could be read";
    let unread = |key: &str| {
        let said = said(&scratch, &repo, key);
        assert!(said.contains(&format!("Commits: {partial}\n")), "{said}");
        let (found, warned) = dev(&scratch, &repo, key);
        assert_eq!(found["partial"], true);
        (found, warned)
    };

    let (_, warned) = dev(&scratch, &repo, "TM-3");
    assert!(warned.contains("scanned local main"), "{warned}");
    let subject = "a Closes or Refs in the subject is not read; put it in the body";
    assert!(warned.contains(subject), "{warned}");
    let (one, warned) = dev(&scratch, &repo, "TM-1");
    assert_eq!(one["commits"][0]["closes"], false);
    assert!(warned.contains(subject), "its Refs line is read: {warned}");
    // git warns of this beside every command, and leaves nothing out.
    let old = ["config", "core.fsyncObjectFiles", "true"];
    git(&scratch, &repo, &old);
    let none = said(&scratch, &repo, "TM-3");
    let none_on =
        "Commits: none on main or a branch named for it has a Closes or Refs line for it\n";
    assert!(none.ends_with(none_on), "{none}");

    let head = text(&git(&scratch, &repo, &["rev-parse", "HEAD"]).stdout);
    fs::write(repo.join(".git/shallow"), head).unwrap();
    let (_, warned) = unread("TM-2");
    assert!(warned.contains("this clone is shallow"), "{warned}");
    // Merged, past where this clone's history ends.
    git(&scratch, &repo, &["branch", "tm-2-merged", &merged]);
    let (found, _) = dev(&scratch, &repo, "TM-2");
    assert_eq!(found["commits"][0]["merged"], Value::Null, "not known");
    git(&scratch, &repo, &["branch", "-D", "tm-2-merged"]);
    fs::remove_file(repo.join(".git/shallow")).unwrap();

    // git lists the other refs, and exits 0.
    let broken = repo.join(".git/refs/heads/tm-3-broken");
    fs::write(&broken, "damaged").unwrap();
    let (_, warned) = unread("TM-3");
    let missing = "a branch may be missing, since git said: ";
    assert!(warned.contains(missing), "{warned}");
    assert!(warned.contains("tm-3-broken"), "{warned}");
    let branches = format!("Branches: {partial}\n");
    assert!(said(&scratch, &repo, "TM-3").contains(&branches));
    fs::remove_file(&broken).unwrap();

    git(&scratch, &repo, &["branch", "-m", "main", "tm-1-only"]);
    git(&scratch, &repo, &["remote", "add", "origin", "nowhere"]);
    let (found, warned) = dev(&scratch, &repo, "TM-1");
    assert_eq!(found["default_branch"], Value::Null);
    assert_eq!(ids(&found).len(), 1, "on its branch");
    assert_eq!(found["commits"][0]["merged"], Value::Null, "not known");
    let unknown = "only commits on its branches are listed, and not whether they merged: ";
    assert!(warned.contains(unknown), "{warned}");
    let fix = "; git fetch origin && git remote set-head origin --auto";
    assert!(warned.contains(fix), "{warned}");
    let (found, _) = unread("TM-2");
    assert_eq!(ids(&found), [""; 0], "HEAD's commits are not its own");
    let damaged = ["main", "tm-2-x"].map(|name| repo.join(".git/refs/heads").join(name));
    for branch in &damaged {
        fs::write(branch, "damaged").unwrap();
    }
    let (_, warned) = unread("TM-2");
    for name in ["main", "tm-2-x"] {
        let said = format!("ignoring broken ref refs/heads/{name}");
        assert_eq!(warned.matches(&said).count(), 1, "said once: {warned}");
    }
    for branch in &damaged {
        fs::remove_file(branch).unwrap();
    }

    fs::write(repo.join(".git/HEAD"), "damaged").unwrap();
    let (found, warned) = dev(&scratch, &repo, "TM-1");
    assert_eq!(found, Value::Null, "not none");
    let unread = "the branches and commits were not read: git rev-parse failed";
    assert!(warned.contains(unread), "{warned}");
}
