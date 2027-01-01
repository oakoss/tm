//! `tm git scan`: Issues a `Closes` line names on the default branch move to
//! done, with a comment naming where they shipped.

use std::fs;
use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use tm_core::Actor;

use crate::support::{self, Scratch, git, git_with, initialized, set, text, tm, tm_command};

/// An empty commit on the current branch, returning its id.
pub(crate) fn commit(scratch: &Scratch, repo: &Path, subject: &str, body: &str) -> String {
    let message = format!("{subject}\n\n{body}");
    let args = ["commit", "-q", "--allow-empty", "-m", &message];
    git(scratch, repo, &args);
    text(&git(scratch, repo, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned()
}

fn scan(scratch: &Scratch, repo: &Path) -> Value {
    let out = tm(scratch, repo, &["--json", "git", "scan"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn show(scratch: &Scratch, repo: &Path, key: &str) -> Value {
    let out = tm(scratch, repo, &["--json", "show", key]);
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
}

fn status(scratch: &Scratch, repo: &Path, key: &str) -> Value {
    show(scratch, repo, key)["fields"]["status"].clone()
}

#[test]
fn closes_lines_on_the_default_branch_move_their_issues_to_done() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let mut new = |title: &str| store.create_issue(&jace, project, "task", title).unwrap().0;
    let titles = ["one", "two", "x", "side", "colon", "low", "shelf", "hand"];
    let [_, two, cancelled, _, _, low, shelved, by_hand] = titles.map(&mut new);
    store.ask(&jace, low, "Which?", &[], "kim", None).unwrap();
    set(&mut store, project, two, "status", json!("in_review"));
    set(&mut store, project, cancelled, "status", json!("cancelled"));
    set(&mut store, project, shelved, "archived", json!(true));
    set(&mut store, project, by_hand, "status", json!("done"));
    let claude = Actor::agent("claude", "jace");
    store.take(&claude, two, None).unwrap();

    let first = commit(&scratch, &repo, "feat: one (#7)", "Closes TM-1, TM-2.");
    let body = "Closes TM-1\nCloses TM-3, TM-8";
    let again = commit(&scratch, &repo, "fix: again", body);
    let others = "Closes TM-99\nCloses ENG-1";
    commit(&scratch, &repo, "chore: others", others);
    commit(&scratch, &repo, "fix: colon", "  Closes: TM-5");
    commit(&scratch, &repo, "fix: lower", "closes tm-6\ncloses TM-7");
    git(&scratch, &repo, &["switch", "--quiet", "-c", "side"]);
    commit(&scratch, &repo, "feat: unmerged", "Closes TM-4");
    git(&scratch, &repo, &["switch", "--quiet", "main"]);

    let dry = tm(&scratch, &repo, &["--json", "git", "scan", "--dry-run"]);
    let dry: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry["data"]["dry_run"], true);
    assert_eq!(dry["data"]["moved"][0]["batch"], Value::Null);
    assert_eq!(status(&scratch, &repo, "TM-1"), "todo", "nothing written");
    let dry = text(&tm(&scratch, &repo, &["git", "scan", "--dry-run"]).stdout);
    assert!(dry.ends_with("dry run: nothing was written\n"), "{dry}");

    let out = tm(&scratch, &repo, &["git", "scan"]);
    assert!(out.status.success(), "{out:?}");
    let shown = text(&out.stdout);
    let short = &first[..7];
    let one = format!("TM-1  status: todo → done  ({short}, #7)\nTM-1: undo with tm undo ");
    assert!(shown.starts_with(&one), "{shown}");
    let two_line = format!("TM-2  status: in_review → done  ({short}, #7)\n");
    assert!(shown.contains(&two_line), "{shown}");
    let warned = text(&out.stderr);
    assert!(warned.contains("TM-3 is cancelled"), "{warned}");
    let unknown = "closes TM-99, which is no Issue";
    assert!(warned.contains(unknown), "{warned}");
    assert!(!warned.contains("ENG-1"), "{warned}");
    let local = "scanned local main, since it tracks no remote branch";
    assert!(warned.contains(local), "{warned}");

    let one = show(&scratch, &repo, "TM-1");
    assert_eq!(one["fields"]["status"], "done");
    let body = &one["comments"][0]["body"];
    let both = format!("shipped in {first}, #7; also closed by {again}");
    assert_eq!(*body, both);
    let hand = show(&scratch, &repo, "TM-8");
    assert_eq!(hand["comments"], json!([]), "done by hand is left alone");
    let two = show(&scratch, &repo, "TM-2");
    assert_eq!(two["fields"]["status"], "done");
    assert_eq!(two["claim"], Value::Null, "finishing releases it");
    assert_eq!(status(&scratch, &repo, "TM-3"), "cancelled");
    assert_eq!(status(&scratch, &repo, "TM-4"), "todo", "not on main");
    assert_eq!(status(&scratch, &repo, "TM-5"), "done", "with a colon");
    assert_eq!(status(&scratch, &repo, "TM-6"), "done", "in lowercase");
    let six = show(&scratch, &repo, "TM-6");
    assert_eq!(
        six["fields"].get("waiting_on"),
        None,
        "finished waits on no one"
    );
    assert_eq!(status(&scratch, &repo, "TM-7"), "todo", "archived");

    let reopen = tm(&scratch, &repo, &["move", "TM-1", "todo"]);
    assert!(reopen.status.success(), "{reopen:?}");
    let out = tm(&scratch, &repo, &["git", "scan"]);
    let nothing = "nothing to move: no new Closes line on main names an open Issue\n";
    assert_eq!(text(&out.stdout), nothing);
    assert_eq!(status(&scratch, &repo, "TM-1"), "todo", "a reopen stays");
    let dry = tm(&scratch, &repo, &["git", "scan", "--dry-run"]);
    let marked = format!("{nothing}dry run: nothing was written\n");
    assert_eq!(text(&dry.stdout), marked, "a dry run always says so");

    commit(&scratch, &repo, "fix: really (#11)", "Closes TM-1");
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["moved"][0]["pr"], 11, "a new Closes line");
}

#[test]
fn an_agents_scan_finishes_an_issue_another_agent_holds() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let issue = store
        .create_issue(&jace, project, "task", "held")
        .unwrap()
        .0;
    store
        .take(&Actor::agent("claude", "jace"), issue, None)
        .unwrap();
    commit(&scratch, &repo, "feat: held (#3)", "Closes TM-1");

    let out = tm_command()
        .args(["--json", "git", "scan"])
        .current_dir(&repo)
        .env("TM_HOME", scratch.home())
        .env("TM_ACTOR", "jace")
        .env("TM_AGENT", "codex")
        .env("GIT_CONFIG_GLOBAL", scratch.git_config())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let held = show(&scratch, &repo, "TM-1");
    assert_eq!(held["fields"]["status"], "done");
    assert_eq!(held["claim"], Value::Null, "a merged Closes line ends it");
}

/// An empty commit whose committer time is `at`, in Unix seconds.
pub(crate) fn commit_at(scratch: &Scratch, repo: &Path, at: i64, body: &str) -> String {
    let message = format!("chore: dated\n\n{body}");
    let date = format!("@{at} +0000");
    let args = ["commit", "-q", "--allow-empty", "-m", &message];
    git_with(scratch, repo, &args, &[("GIT_COMMITTER_DATE", &date)]);
    text(&git(scratch, repo, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned()
}

#[test]
fn an_imported_trackers_old_ids_close_no_issue_they_happen_to_spell() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let made = store.project_created_ms(project).unwrap().unwrap();

    // Written before the Project: another tracker's ids, read silently.
    commit_at(
        &scratch,
        &repo,
        made / 1000 - 60,
        "Closes tm-1\nCloses TM-9",
    );
    // After the Project, before the Issue it would name.
    commit_at(&scratch, &repo, made / 1000, "Closes TM-2");
    support::wait_until((made / 1000 + 1) * 1000);
    let file = scratch.0.join("records.jsonl");
    let record = json!({
        "_type": "issue", "source": "beads:tm-3", "project": "TM", "type": "task",
        "title": "imported", "status": "todo",
    });
    std::fs::write(&file, record.to_string()).unwrap();
    let imported = tm(
        &scratch,
        &repo,
        &["import", "--records", file.to_str().unwrap()],
    );
    assert!(imported.status.success(), "{imported:?}");
    for title in ["two", "three"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    // TM-1 is the import; TM-3 is "three", which beads' tm-3 is not.
    let old_id = commit(&scratch, &repo, "fix: old id", "Closes tm-3");
    let key = commit(&scratch, &repo, "fix: key", "Closes TM-2");

    let doc = scan(&scratch, &repo);
    let warnings = doc["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .all(|w| w.as_str().unwrap().starts_with("scanned local main")),
        "no Closes line warns: {doc}"
    );
    let moved: Vec<_> = doc["data"]["moved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|moved| (moved["key"].clone(), moved["commit"].clone()))
        .collect();
    assert_eq!(
        moved,
        [(json!("TM-1"), json!(old_id)), (json!("TM-2"), json!(key))]
    );
    assert_eq!(status(&scratch, &repo, "TM-3"), "todo");
}

#[test]
fn an_import_id_matches_only_as_written_and_only_when_one_issue_came_from_it() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let file = scratch.0.join("records.jsonl");
    let records: Vec<String> = ["beads:tm-2", "beads:tm-4", "beads:tm-6", "jira:tm-6"]
        .iter()
        .map(|source| {
            json!({
                "_type": "issue", "source": source, "project": "TM", "type": "task",
                "title": source, "status": "todo",
            })
            .to_string()
        })
        .collect();
    std::fs::write(&file, records.join("\n")).unwrap();
    let imported = tm(
        &scratch,
        &repo,
        &["import", "--records", file.to_str().unwrap()],
    );
    assert!(imported.status.success(), "{imported:?}");
    let jace = Actor::human("jace");
    for title in ["five", "six"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    // TM-1 to TM-4 came from the sources above, in order.
    commit(
        &scratch,
        &repo,
        "fix: ids",
        "Closes tm-2, TM-2\nCloses TM-4\ncloses tm-6",
    );

    let doc = scan(&scratch, &repo);
    let moved: Vec<_> = doc["data"]["moved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|moved| moved["key"].clone())
        .collect();
    assert_eq!(
        moved,
        [json!("TM-1"), json!("TM-2"), json!("TM-4")],
        "{doc}"
    );
    let ambiguous =
        "closes tm-6, but more than one imported Issue came from that id, so none moved";
    assert!(
        doc["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().ends_with(ambiguous)),
        "{doc}"
    );
    for key in ["TM-3", "TM-6"] {
        assert_eq!(status(&scratch, &repo, key), "todo", "{key}");
    }
}

#[test]
fn a_renamed_projects_old_and_new_keys_close_one_issue_once() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    store.create_issue(&jace, project, "task", "t").unwrap();
    let a = commit(&scratch, &repo, "fix: a (#1)", "Closes TM-1");
    let renamed = store.rename_project(&jace, project, Some("NEW"), None);
    renamed.unwrap();
    let b = commit(&scratch, &repo, "fix: b (#2)", "Closes TM-1, NEW-1");
    // A comment naming a commit is not a scan's record.
    let note = tm(&scratch, &repo, &["comment", "NEW-1", &format!("see {a}")]);
    assert!(note.status.success(), "{note:?}");
    // tm reads the log as UTF-8 whatever git would print it in.
    let utf16 = ["config", "i18n.logOutputEncoding", "UTF-16"];
    git(&scratch, &repo, &utf16);

    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["moved"].as_array().unwrap().len(), 1);
    let comments = show(&scratch, &repo, "NEW-1")["comments"].clone();
    let record = format!("shipped in {a}, #1; also closed by {b}, #2");
    assert_eq!(comments[1]["body"], record, "each commit once");
    let reopen = tm(&scratch, &repo, &["move", "NEW-1", "todo"]);
    assert!(reopen.status.success(), "{reopen:?}");
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["moved"], json!([]), "both Keys were recorded");
}

#[test]
fn a_scan_reads_the_remotes_default_branch_as_last_fetched() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let (child, _) = store.create_issue(&jace, project, "task", "c").unwrap();
    let (epic, _) = store.create_issue(&jace, project, "epic", "e").unwrap();
    let parent = json!(epic.to_string());
    set(&mut store, project, child, "parent", parent);
    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    let clone = ["clone", "--quiet", "--bare", ".", remote];
    git(&scratch, &repo, &clone);
    git(&scratch, &repo, &["remote", "add", "origin", remote]);
    git(&scratch, &repo, &["fetch", "--quiet", "origin"]);
    // A fetch may set origin/HEAD; without it, main's upstream is read.
    git(&scratch, &repo, &["remote", "set-head", "origin", "-d"]);
    let track = ["branch", "--set-upstream-to", "origin/main"];
    git(&scratch, &repo, &track);
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "origin/main", "main's upstream");
    assert_eq!(doc["warnings"], json!([]));
    git(&scratch, &repo, &["remote", "set-head", "origin", "main"]);
    // A tag of the branch's name must not shadow it.
    git(&scratch, &repo, &["tag", "origin/main"]);

    // No blank line: git's %s would join both lines into the subject.
    let shipped = commit(&scratch, &repo, "feat: c (#9)\nCloses TM-1", "");
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "origin/main");
    assert_eq!(doc["data"]["moved"], json!([]), "not fetched yet");

    git(&scratch, &repo, &["push", "--quiet", "origin", "main"]);
    git(&scratch, &repo, &["fetch", "--quiet", "origin"]);
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["warnings"], json!([]));
    let moved = &doc["data"]["moved"][0];
    let batch = moved["batch"].as_str().unwrap();
    let expected = json!({
        "id": child.to_string(),
        "key": "TM-1",
        "from": "todo",
        "to": "done",
        "commit": shipped,
        "pr": 9,
        "batch": batch,
    });
    assert_eq!(*moved, expected);
    assert_eq!(doc["data"]["next"], json!(["tm move TM-2 done"]));

    let undone = tm(&scratch, &repo, &["undo", batch]);
    assert!(undone.status.success(), "{undone:?}");
    let child = show(&scratch, &repo, "TM-1");
    assert_eq!(child["fields"]["status"], "todo");
    assert_eq!(child["comments"][0]["retracted"], true, "one batch");
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["moved"], json!([]), "an undo stays");

    git(&scratch, &repo, &["remote", "set-head", "origin", "-d"]);
    let tracked = "refs/remotes/origin/main";
    git(&scratch, &repo, &["update-ref", "-d", tracked]);
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "main");
    let gone = "since origin/main, the branch it tracks, is gone";
    let warned = doc["warnings"].to_string();
    assert!(warned.contains(gone), "{warned}");
}

#[test]
fn a_scan_names_the_branch_it_falls_back_to_or_fails() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    git(&scratch, &repo, &["branch", "master"]);
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "main", "main before master");
    git(&scratch, &repo, &["branch", "--set-upstream-to", "master"]);
    let warned = scan(&scratch, &repo)["warnings"].to_string();
    let local = "scanned local main, since it tracks no remote branch";
    assert!(warned.contains(local), "a local upstream: {warned}");

    // refs/heads/main/wip matches a for-each-ref pattern for main.
    git(&scratch, &repo, &["branch", "-m", "main", "main/wip"]);
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "master");

    git(&scratch, &repo, &["branch", "-D", "master"]);
    let out = tm(&scratch, &repo, &["--json", "git", "scan"]);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "no_branch", "{doc}");
    assert_eq!(doc["fix"], Value::Null, "no origin to set a head on");
    let message = doc["message"].as_str().unwrap();
    assert!(message.ends_with("no main or master branch"), "{message}");

    let elsewhere = scratch.0.join("elsewhere.git");
    let elsewhere = elsewhere.to_str().unwrap();
    git(&scratch, &repo, &["remote", "add", "origin", elsewhere]);
    let out = tm(&scratch, &repo, &["--json", "git", "scan"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let fix = "git fetch origin && git remote set-head origin --auto";
    assert_eq!(doc["fix"], fix, "{doc}");
}

#[test]
fn a_scan_says_which_damaged_branch_it_could_not_read() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    store.create_issue(&jace, project, "task", "one").unwrap();
    let damage = |name: &str| fs::write(repo.join(".git").join(name), "damaged").unwrap();
    let missed = |name: &str| {
        format!("Closes lines may be missed, since git said: warning: ignoring broken ref {name}")
    };
    // git warns of this beside every command, and leaves nothing out.
    let old = ["config", "core.fsyncObjectFiles", "true"];
    git(&scratch, &repo, &old);

    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    let clone = ["clone", "--quiet", "--bare", ".", remote];
    git(&scratch, &repo, &clone);
    git(&scratch, &repo, &["remote", "add", "origin", remote]);
    git(&scratch, &repo, &["fetch", "--quiet", "origin"]);
    let track = ["branch", "--set-upstream-to", "origin/main"];
    git(&scratch, &repo, &track);
    git(&scratch, &repo, &["remote", "set-head", "origin", "main"]);
    assert_eq!(scan(&scratch, &repo)["warnings"], json!([]));

    // Local main lacks what origin/main closed.
    let shipped = commit(&scratch, &repo, "feat: one", "Closes TM-1");
    git(&scratch, &repo, &["push", "--quiet", "origin", "main"]);
    git(&scratch, &repo, &["reset", "--quiet", "--hard", "HEAD~1"]);
    damage("refs/remotes/origin/main");
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "main");
    assert_eq!(doc["data"]["moved"], json!([]));
    let fallback = "scanned local main, since origin/main, the branch it tracks, is gone or damaged, so commits not yet pushed count as merged";
    let warnings = json!([fallback, missed("refs/remotes/origin/main")]);
    assert_eq!(doc["warnings"], warnings);

    git(&scratch, &repo, &["reset", "--quiet", "--hard", &shipped]);
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["moved"][0]["key"], "TM-1");
    assert_eq!(doc["warnings"], warnings);

    // git removes no remote with a ref it cannot read.
    fs::remove_file(repo.join(".git/refs/remotes/origin/main")).unwrap();
    git(&scratch, &repo, &["remote", "remove", "origin"]);
    git(&scratch, &repo, &["switch", "--quiet", "-c", "master"]);
    damage("refs/heads/main");
    let doc = scan(&scratch, &repo);
    assert_eq!(doc["data"]["branch"], "master");
    let warned = doc["warnings"].as_array().unwrap();
    assert!(warned.contains(&json!(missed("refs/heads/main"))), "{doc}");

    git(&scratch, &repo, &["branch", "-m", "master", "other"]);
    let out = tm(&scratch, &repo, &["--json", "git", "scan"]);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"], "no_branch", "{doc}");
    let message = doc["message"].as_str().unwrap();
    let damaged = "no main or master branch git can read; git said: warning: ignoring broken ref refs/heads/main";
    assert!(message.ends_with(damaged), "{message}");
}

#[test]
fn a_scan_warns_only_of_a_damaged_branch_it_might_have_read() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    for branch in ["master", "trunk"] {
        git(&scratch, &repo, &["branch", branch]);
    }
    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    let clone = ["clone", "--quiet", "--bare", ".", remote];
    git(&scratch, &repo, &clone);
    git(&scratch, &repo, &["remote", "add", "origin", remote]);
    git(&scratch, &repo, &["fetch", "--quiet", "origin"]);
    for branch in ["main", "master"] {
        let track = format!("--set-upstream-to=origin/{branch}");
        git(&scratch, &repo, &["branch", &track, branch]);
    }
    let refs = repo.join(".git/refs");
    let damage = |name: &str| fs::write(refs.join(name), "damaged").unwrap();
    let scanned = || {
        let doc = scan(&scratch, &repo);
        let warnings = doc["warnings"].as_array().unwrap().clone();
        (doc["data"]["branch"].clone(), warnings)
    };
    let missed = |name: &str| {
        json!(format!(
            "Closes lines may be missed, since git said: warning: ignoring broken ref refs/{name}"
        ))
    };

    git(&scratch, &repo, &["remote", "set-head", "origin", "main"]);
    let whole = fs::read(refs.join("heads/master")).unwrap();
    damage("remotes/origin/master");
    assert_eq!(scanned(), (json!("origin/main"), vec![]), "origin/HEAD");
    git(&scratch, &repo, &["remote", "set-head", "origin", "-d"]);
    let unsure = vec![missed("remotes/origin/master")];
    assert_eq!(scanned(), (json!("origin/main"), unsure));

    fs::write(refs.join("remotes/origin/master"), &whole).unwrap();
    damage("heads/master");
    assert_eq!(scanned(), (json!("origin/main"), vec![]), "main is first");

    fs::write(refs.join("heads/master"), &whole).unwrap();
    damage("heads/main");
    let unsure = vec![missed("heads/main")];
    assert_eq!(scanned(), (json!("origin/master"), unsure));
}

#[test]
fn a_scan_says_when_origin_head_is_set_but_names_no_branch_it_can_read() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    store.create_issue(&jace, project, "task", "one").unwrap();
    git(&scratch, &repo, &["branch", "trunk"]);
    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    let clone = ["clone", "--quiet", "--bare", ".", remote];
    git(&scratch, &repo, &clone);
    let add = ["remote", "add", "-m", "main", "origin", remote];
    git(&scratch, &repo, &add);
    let local = "scanned local main, since it tracks no remote branch, so commits not yet pushed count as merged";
    let not_fetched = scan(&scratch, &repo);
    assert_eq!(not_fetched["warnings"], json!([local]), "nothing to lose");
    git(&scratch, &repo, &["fetch", "--quiet", "origin"]);
    let track = ["branch", "--set-upstream-to=origin/main", "main"];
    git(&scratch, &repo, &track);
    let origin = repo.join(".git/refs/remotes/origin");
    let whole = fs::read(origin.join("main")).unwrap();
    let warnings = || {
        let doc = scan(&scratch, &repo);
        assert_eq!(doc["data"]["branch"], "origin/main");
        doc["warnings"].clone()
    };
    let lost = "origin/HEAD points at no branch git can read (to set it again: git fetch origin; git remote set-head origin --auto)";
    let missed = json!([format!("Closes lines may be missed, since {lost}")]);

    git(&scratch, &repo, &["remote", "set-head", "origin", "-d"]);
    assert_eq!(warnings(), json!([]), "not set");

    git(&scratch, &repo, &["remote", "set-head", "origin", "trunk"]);
    fs::write(origin.join("trunk"), "damaged").unwrap();
    let damaged = "Closes lines may be missed, since git said: warning: ignoring broken ref refs/remotes/origin/trunk";
    assert_eq!(warnings(), json!([damaged]), "set-head would fail");
    fs::remove_file(origin.join("trunk")).unwrap();
    assert_eq!(warnings(), missed, "its branch is gone");
    let dev = tm(&scratch, &repo, &["--json", "show", "TM-1", "--dev"]);
    let dev: Value = serde_json::from_slice(&dev.stdout).unwrap();
    assert_eq!(dev["data"]["dev"]["partial"], true);
    let unseen = json!([format!("some merges may not be seen, since {lost}")]);
    assert_eq!(dev["warnings"], unseen);

    fs::write(origin.join("HEAD"), whole).unwrap();
    assert_eq!(warnings(), missed, "a commit, not a branch");
    // set-head alone fails on a branch not fetched.
    fs::remove_file(origin.join("main")).unwrap();
    git(&scratch, &repo, &["fetch", "--quiet", "origin"]);
    let set_head = ["remote", "set-head", "origin", "--auto"];
    git(&scratch, &repo, &set_head);
    assert_eq!(warnings(), json!([]), "set again");
}

#[test]
fn a_scan_with_no_branch_to_read_offers_only_a_fix_that_works() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    git(&scratch, &repo, &["branch", "-m", "main", "trunk"]);
    let remote = scratch.0.join("remote.git");
    let remote = remote.to_str().unwrap();
    let clone = ["clone", "--quiet", "--bare", ".", remote];
    git(&scratch, &repo, &clone);
    git(&scratch, &repo, &["remote", "add", "origin", remote]);
    let refs = repo.join(".git/refs");
    let local = refs.join("heads/main");
    let tracked = refs.join("remotes/origin/trunk");
    // The fix offered, once the error names each ref of `damaged`.
    let fix = |damaged: &[&str]| {
        let out = tm(&scratch, &repo, &["--json", "git", "scan"]);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"], "no_branch", "{doc}");
        let said = damaged
            .iter()
            .map(|name| format!("warning: ignoring broken ref refs/{name}"))
            .collect::<Vec<_>>()
            .join("; ");
        let message = doc["message"].as_str().unwrap();
        assert!(message.ends_with(&said), "{message}");
        doc["fix"].clone()
    };
    let branch = || scan(&scratch, &repo)["data"]["branch"].clone();

    fs::write(&local, "damaged").unwrap();
    assert_eq!(fix(&["heads/main"]), Value::Null, "neither command works");
    fs::remove_file(&local).unwrap();
    let never_fetched = fix(&[]);
    let steps = ["fetch origin", "remote set-head origin --auto"];
    assert_eq!(
        never_fetched,
        format!("git {} && git {}", steps[0], steps[1])
    );
    for step in steps {
        git(&scratch, &repo, &step.split(' ').collect::<Vec<_>>());
    }
    assert_eq!(branch(), "origin/trunk");

    fs::write(&tracked, "damaged").unwrap();
    // A fetch may be set to leave origin/HEAD unset.
    let never = ["config", "remote.origin.followRemoteHEAD", "never"];
    git(&scratch, &repo, &never);
    fs::remove_file(refs.join("remotes/origin/HEAD")).unwrap();
    let delete = "delete the file of each damaged origin ref (git rev-parse --git-path REF prints its path), then git fetch origin && git remote set-head origin --auto";
    assert_eq!(fix(&["remotes/origin/trunk"]), delete);
    fs::remove_file(&tracked).unwrap();
    for step in steps {
        git(&scratch, &repo, &step.split(' ').collect::<Vec<_>>());
    }
    assert_eq!(branch(), "origin/trunk");

    git(&scratch, &repo, &["remote", "set-head", "origin", "-d"]);
    fs::write(&local, "damaged").unwrap();
    let set_head = "git remote set-head origin --auto";
    assert_eq!(fix(&["heads/main"]), set_head);
    let set_head: Vec<&str> = set_head.split(' ').skip(1).collect();
    git(&scratch, &repo, &set_head);
    assert_eq!(branch(), "origin/trunk");

    // git would not fetch.
    fs::write(&tracked, "damaged").unwrap();
    let both = ["heads/main", "remotes/origin/trunk"];
    assert_eq!(fix(&both), Value::Null);

    fs::remove_file(&local).unwrap();
    let forget = ["config", "--remove-section", "remote.origin"];
    git(&scratch, &repo, &forget);
    assert_eq!(fix(&["remotes/origin/trunk"]), Value::Null, "no origin");
}
