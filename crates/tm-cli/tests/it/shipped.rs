//! `tm shipped`: what is merged and not released, and what a Release holds.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::releases::{bump, consume, repo, save};
use crate::support::{Scratch, git, git_with, jace, text, tm};

fn said(scratch: &Scratch, repo: &Path, args: &[&str]) -> String {
    let out = tm(scratch, repo, &[&["shipped"], args].concat());
    assert!(out.status.success(), "{out:?}");
    text(&out.stdout)
}

fn doc(scratch: &Scratch, repo: &Path, args: &[&str]) -> Value {
    let out = tm(scratch, repo, &[&["--json", "shipped"], args].concat());
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Each Component's Issues, as `[component, level, [[key, level, states], …]]`.
fn rows(doc: &Value) -> Value {
    let components = doc["data"]["components"].as_array().unwrap().iter();
    let rows = components.map(|one| {
        let issues = one["issues"].as_array().unwrap().iter();
        let issues = issues.map(|issue| {
            let commits = issue["commits"].as_array().unwrap().iter();
            let states: Vec<&Value> = commits.map(|commit| &commit["state"]).collect();
            json!([issue["key"], issue["level"], states])
        });
        json!([one["component"], one["level"], issues.collect::<Vec<_>>()])
    });
    rows.collect()
}

fn keys<'a>(doc: &'a Value, list: &str) -> Vec<&'a str> {
    let issues = doc["data"][list].as_array().unwrap().iter();
    issues.map(|issue| issue["key"].as_str().unwrap()).collect()
}

#[test]
fn issues_are_listed_by_component_until_a_release_holds_them() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    assert_eq!(
        said(&scratch, &repo, &[]),
        "found nothing merged on main that waits for a Release\n"
    );
    bump(&repo, "one.md", "a: minor\n");
    bump(&repo, "b.md", "b: patch\n");
    let one = save(
        &scratch,
        &repo,
        "Closes TM-1\nCloses TM-1\nRefs TM-2\nRefs TM-1",
    );
    save(&scratch, &repo, "Closes TM-3");
    bump(&repo, "two.md", "a: patch\n");
    let two = save(&scratch, &repo, "Refs TM-1\nCloses TM-4");

    let (one, two) = (&one[..7], &two[..7]);
    let waiting = said(&scratch, &repo, &[]);
    let listed = format!(
        "Merged on main and not released yet\n\n\
         a (minor): 3 Issues\n  \
         TM-4  patch  issue 4  ({two})\n  \
         TM-1  minor  issue 1  ({two}, {one})\n  \
         TM-2  minor  issue 2  (part of it, {one})\n\n\
         b (patch): 2 Issues\n  \
         TM-1  patch  issue 1  ({one})\n  \
         TM-2  patch  issue 2  (part of it, {one})\n\n\
         1 Issue merged since the last Release with no version bump asked for: TM-3\n"
    );
    assert_eq!(waiting, listed);

    // The first Release leaves two.md for the next.
    consume(&repo, &["one.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@0.1.0"]);
    consume(&repo, &["two.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@0.2.0"]);
    let waiting = doc(&scratch, &repo, &[]);
    let waits = json!(["waiting"]);
    let b = json!([["TM-1", "patch", waits], ["TM-2", "patch", waits]]);
    assert_eq!(rows(&waiting), json!([["b", "patch", b]]));
    assert_eq!(waiting["data"]["no_bump"], json!([]), "it is released");
    assert_eq!(waiting["data"]["release"], Value::Null);
    assert_eq!(waiting["data"]["branch"], "main");

    let first = doc(&scratch, &repo, &["a@0.1.0"]);
    let released = json!(["released"]);
    let both = json!([["TM-1", "minor", released], ["TM-2", "minor", released]]);
    assert_eq!(rows(&first), json!([["a", "minor", both]]));
    assert_eq!(keys(&first, "no_bump"), ["TM-3"]);
    assert_eq!(first["data"]["release"], "a@0.1.0");
    assert_eq!(first["data"]["partial"], false);
    assert_eq!(
        said(&scratch, &repo, &["a@0.2.0"]),
        format!(
            "Shipped in a@0.2.0\n\na (patch): 2 Issues\n  TM-4  patch  issue 4  ({two})\n  \
             TM-1  patch  issue 1  (part of it, {two})\n"
        )
    );
}

#[test]
fn an_issue_is_given_whole_in_json() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    save(&scratch, &repo, "Refs TM-2");
    save(&scratch, &repo, "Refs TM-2");
    bump(&repo, "one.md", "a: minor\n");
    git(&scratch, &repo, &["add", "--all"]);
    let message = "feat: a change (#7)\n\nCloses TM-1";
    git(&scratch, &repo, &["commit", "--quiet", "-m", message]);
    let head = git(&scratch, &repo, &["rev-parse", "HEAD"]);
    let doc = doc(&scratch, &repo, &[]);
    let mut issue = doc["data"]["components"][0]["issues"][0].clone();
    assert!(issue["id"].take().is_string());
    let commit = json!({
        "commit": text(&head.stdout).trim(), "pr": 7, "closes": true, "level": "minor",
        "state": "waiting",
    });
    let whole = json!({
        "id": null, "key": "TM-1", "title": "issue 1", "status": "todo", "closed": true, "level": "minor",
        "commits": [commit],
    });
    assert_eq!(issue, whole);
    assert!(said(&scratch, &repo, &[]).contains("  TM-1  minor  issue 1  (#7)\n"));
    assert_eq!(keys(&doc, "no_bump"), ["TM-2"]);
    let commits = doc["data"]["no_bump"][0]["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0]["closes"], false);
    assert_eq!(doc["data"]["no_bump"][0]["closed"], false);

    let out = tm(&scratch, &repo, &["move", "TM-1", "cancelled"]);
    assert!(out.status.success(), "{out:?}");
    let cancelled = said(&scratch, &repo, &[]);
    assert!(
        cancelled.contains("  TM-1  minor  issue 1  (cancelled, #7)\n"),
        "{cancelled}"
    );
}

#[test]
fn every_merged_issue_is_in_some_list() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "v0.1.0"]);
    bump(&repo, "none.md", "a: none\n");
    save(&scratch, &repo, "Closes TM-1");
    bump(&repo, "empty.md", "");
    save(&scratch, &repo, "Closes TM-2");
    bump(&repo, "huge.md", "a: huge\n");
    save(&scratch, &repo, "Closes TM-3");
    bump(&repo, "part.md", "a: minor\n");
    save(&scratch, &repo, "Refs TM-4");
    bump(&repo, "core.md", "core: minor\n");
    save(&scratch, &repo, "Closes TM-5");
    // It has a row already.
    save(&scratch, &repo, "Refs TM-5");

    let waiting = doc(&scratch, &repo, &[]);
    assert_eq!(keys(&waiting, "no_bump"), ["TM-2", "TM-1"]);
    assert_eq!(keys(&waiting, "unread"), ["TM-3"]);
    assert_eq!(waiting["data"]["partial"], true);
    let text = said(&scratch, &repo, &[]);
    let unread = "1 Issue merged since the last Release with a bump file that cannot be read: TM-3";
    assert!(text.contains(unread), "{text}");

    // core is released and `a` is not: its bump file is still there.
    consume(&repo, &["none.md", "empty.md", "huge.md", "core.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "v0.2.0"]);
    let waiting = doc(&scratch, &repo, &[]);
    let a = json!([["TM-4", "minor", ["waiting"]]]);
    assert_eq!(rows(&waiting), json!([["a", "minor", a]]));
    let second = doc(&scratch, &repo, &["v0.2.0"]);
    let core = json!([["TM-5", "minor", ["released"]]]);
    assert_eq!(rows(&second), json!([["core", "minor", core]]));
    assert_eq!(keys(&second, "no_bump"), ["TM-2", "TM-1"]);
    assert_eq!(keys(&second, "unread"), ["TM-3"]);

    // `a` gets tags of its own, and the Issue's last part needs no bump.
    consume(&repo, &["part.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@0.1.0"]);
    save(&scratch, &repo, "Closes TM-4");
    assert_eq!(keys(&doc(&scratch, &repo, &[]), "no_bump"), ["TM-4"]);
    let first = doc(&scratch, &repo, &["a@0.1.0"]);
    let a = json!([["TM-4", "minor", ["released"]]]);
    assert_eq!(rows(&first), json!([["a", "minor", a]]));
    assert_eq!(rows(&doc(&scratch, &repo, &["v0.2.0"])), rows(&second));
}

#[test]
fn what_one_component_releases_leaves_the_others_waiting() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    bump(&repo, "b.md", "b: minor\n");
    let b = save(&scratch, &repo, "Closes TM-1\nCloses TM-99");
    bump(&repo, "both.md", "a: minor\nb: patch\n");
    save(&scratch, &repo, "Refs TM-2");
    bump(&repo, "huge.md", "b: huge\n");
    save(&scratch, &repo, "Closes TM-3");
    save(&scratch, &repo, "Closes TM-2");
    // Only a's part of both.md is released.
    bump(&repo, "both.md", "b: patch\n");
    save(&scratch, &repo, "");
    for tag in ["a@0.1.0", "a-v0.1.0"] {
        git(&scratch, &repo, &["tag", tag]);
    }
    // A branch named like the tag must not hide it.
    git(&scratch, &repo, &["branch", "a@0.1.0", "HEAD~4"]);

    let waiting = doc(&scratch, &repo, &[]);
    let waits = json!(["waiting"]);
    let b_rows = json!([["TM-2", "patch", waits], ["TM-1", "minor", waits]]);
    assert_eq!(rows(&waiting), json!([["b", "minor", b_rows]]));
    assert_eq!(keys(&waiting, "unread"), ["TM-3"]);
    assert_eq!(waiting["data"]["unread"][0]["closed"], true);
    let note = format!("{}: TM-99 is no Issue", &b[..7]);
    assert!(waiting["warnings"].to_string().contains(&note), "{waiting}");

    for tag in ["a@0.1.0", "a-v0.1.0"] {
        let first = doc(&scratch, &repo, &[tag]);
        let a = json!([["TM-2", "minor", ["released"]]]);
        assert_eq!(rows(&first), json!([["a", "minor", a]]), "{tag}");
        assert_eq!(keys(&first, "unread"), Vec::<&str>::new());
        let warnings = first["warnings"].to_string();
        assert!(!warnings.contains("TM-99"), "{first}");
        assert!(
            !warnings.contains("huge.md"),
            "of another's commit: {first}"
        );
        assert_eq!(first["data"]["partial"], false);
        // The commit that closes it asked for no bump, and is in this Release.
        let issue = &first["data"]["components"][0]["issues"][0];
        assert_eq!(issue["commits"][0]["closes"], false);
        assert_eq!(issue["closed"], true);
        let held = said(&scratch, &repo, &[tag]);
        assert!(held.contains("  TM-2  minor  issue 2  ("), "{held}");
        assert!(!held.contains("part of it"), "{held}");
    }
}

#[test]
fn a_tag_whose_bump_files_cannot_be_read_is_told() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    bump(&repo, "one.md", "a: minor\n");
    save(&scratch, &repo, "Closes TM-1");
    bump(&repo, "two.md", "a: minor\n");
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@0.1.0"]);
    let object = |name: &str| {
        let id = git(&scratch, &repo, &["rev-parse", name]);
        let id = text(&id.stdout).trim().to_owned();
        repo.join(".git/objects").join(&id[..2]).join(&id[2..])
    };
    let (root, folder) = (object("HEAD^{tree}"), object("HEAD:.changeset"));
    let file = object("HEAD:.changeset/two.md");
    consume(&repo, &["two.md"]);
    save(&scratch, &repo, "");
    assert_eq!(doc(&scratch, &repo, &[])["data"]["partial"], false);
    let why = "git cannot read what the tag a@0.1.0 had yet to release";
    fs::remove_file(file).unwrap();
    let late = "git cannot read bump file two.md as the tag a@0.1.0 has it";
    let told = doc(&scratch, &repo, &[]);
    assert!(told["warnings"].to_string().contains(late), "{told}");
    for lost in [folder, root] {
        fs::remove_file(lost).unwrap();
        for args in [&[][..], &["a@0.1.0"]] {
            let doc = doc(&scratch, &repo, args);
            assert!(doc["warnings"].to_string().contains(why), "{doc}");
            assert_eq!(doc["data"]["partial"], true);
        }
    }
}

#[test]
fn a_release_tagged_off_the_default_branch_lists_its_own_commits() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@1.0.0"]);
    git(&scratch, &repo, &["switch", "--quiet", "-c", "release/1.0"]);
    bump(&repo, "fix.md", "a: patch\n");
    save(&scratch, &repo, "Closes TM-1");
    consume(&repo, &["fix.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@1.0.1"]);
    git(&scratch, &repo, &["tag", "a-v1.0.1"]);
    git(&scratch, &repo, &["switch", "--quiet", "main"]);
    let fix = json!([["a", "patch", [["TM-1", "patch", ["released"]]]]]);
    // Two tags of one version are one Release.
    for tag in ["a@1.0.1", "a-v1.0.1"] {
        assert_eq!(rows(&doc(&scratch, &repo, &[tag])), fix, "{tag}");
    }
    assert_eq!(rows(&doc(&scratch, &repo, &[])), json!([]));
}

#[test]
fn lines_that_name_no_issue_are_told() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "v0.1.0"]);
    bump(&repo, "huge.md", "a: huge\n");
    let missing = save(&scratch, &repo, "Closes TM-99");
    let subject = [
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "Refs TM-1",
        "-m",
        "x",
    ];
    git(&scratch, &repo, &subject);
    let head = git(&scratch, &repo, &["rev-parse", "--short=7", "HEAD"]);
    // From before the Project, so some other tracker's.
    let old = [
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "fix: z",
        "-m",
        "Closes TM-2",
    ];
    let date = [("GIT_COMMITTER_DATE", "2001-01-01T00:00:00Z")];
    git_with(&scratch, &repo, &old, &date);

    let told = |args: &[&str]| -> Vec<String> {
        let doc = doc(&scratch, &repo, args);
        let warnings = doc["warnings"].as_array().unwrap().iter();
        let warnings = warnings.map(|one| one.as_str().unwrap().to_owned());
        warnings
            .filter(|one| !one.starts_with("scanned local main"))
            .collect()
    };
    let head = text(&head.stdout);
    let in_subject = format!(
        "{}: a Closes or Refs in the subject is not read; put it in the body",
        head.trim()
    );
    let unknown = format!("{}: TM-99 is no Issue", &missing[..7]);
    let unread = format!("{}: cannot read its bump file huge.md", &missing[..7]);
    assert_eq!(told(&[]), [unread, in_subject, unknown]);
    assert_eq!(told(&["v0.1.0"]), Vec::<String>::new(), "of other commits");
    assert_eq!(
        said(&scratch, &repo, &[]),
        "found nothing merged on main that waits for a Release, but not everything could be read\n"
    );
}

#[test]
fn what_cannot_be_told_is_said_or_refused() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    let refused = |args: &[&str]| {
        let doc = doc(&scratch, &repo, args);
        let message = doc["message"].as_str().unwrap().to_owned();
        (doc["error"].clone(), message, doc["nearest"].clone())
    };
    let (code, message, nearest) = refused(&["v1.0.0"]);
    assert_eq!((code, nearest), (json!("not_found"), json!([])));
    assert!(message.contains("here; no tag here is, and"), "{message}");
    git(&scratch, &repo, &["tag", "v0.1.0"]);
    git(&scratch, &repo, &["tag", "v0.2.0-rc.1"]);
    // A tag of a folder is no Release, and nothing to warn of.
    git(&scratch, &repo, &["tag", "v0.1.5", "HEAD^{tree}"]);
    for typed in ["v1.0.0", "v0.2.0-rc.1", "v0.1.5", "a@0.1.0"] {
        let (code, message, nearest) = refused(&[typed]);
        assert_eq!((code, nearest), (json!("not_found"), json!(["v0.1.0"])));
        assert!(message.contains("the nearest here: v0.1.0;"), "{message}");
    }
    assert_eq!(
        said(&scratch, &repo, &["v0.1.0"]),
        "found no Issue with a bump file that shipped in v0.1.0\n"
    );

    bump(&repo, "one.md", "a: minor\n");
    save(&scratch, &repo, "Closes TM-1");
    consume(&repo, &["one.md"]);
    bump(&repo, "two.md", "a: patch\n");
    save(&scratch, &repo, "Refs TM-1");
    // Said of an older commit's too.
    let gone = said(&scratch, &repo, &[]);
    assert!(
        gone.contains(")  its bump file is gone or names it no more, so git fetch --tags may"),
        "{gone}"
    );
    let warned = doc(&scratch, &repo, &[])["warnings"].clone();
    assert_eq!(warned.as_array().unwrap().len(), 1, "{warned}");
    assert!(
        warned[0]
            .as_str()
            .unwrap()
            .starts_with("scanned local main")
    );

    // A variable of git's that would make no path match.
    let mut literal = jace(&scratch, &repo, &["shipped"]);
    let literal = literal.env("GIT_LITERAL_PATHSPECS", "1").output().unwrap();
    assert_eq!(text(&literal.stdout), gone);

    fs::write(repo.join(".git/refs/tags/v0.3.0"), "damaged").unwrap();
    let unknown = said(&scratch, &repo, &[]);
    assert!(
        unknown.contains(")  unknown, since git cannot read a tag"),
        "{unknown}"
    );
    for args in [&[][..], &["v0.3.0"], &["v0.1.0"]] {
        let told = doc(&scratch, &repo, args)["warnings"].to_string();
        assert!(told.contains("a Release may be missing"), "{told}");
    }
    assert_eq!(
        said(&scratch, &repo, &["v0.1.0"]),
        "found no Issue with a bump file that shipped in v0.1.0, but not everything could be read\n"
    );
    fs::remove_file(repo.join(".git/refs/tags/v0.3.0")).unwrap();

    let head = git(&scratch, &repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join(".git/shallow"), &head.stdout).unwrap();
    assert_eq!(refused(&[]).0, "shallow_clone");
    fs::remove_file(repo.join(".git/shallow")).unwrap();
    fs::remove_dir_all(repo.join(".changeset")).unwrap();
    save(&scratch, &repo, "");
    assert_eq!(refused(&[]).0, "no_bump_files");
}
