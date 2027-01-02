//! Which Release an Issue shipped in, as `tm show KEY --dev` reads it from
//! bump files and tags.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tm_core::Actor;

use crate::support::{Scratch, git, initialized, text, tm};

/// A repo with Issues TM-1 to TM-9 and a `.changeset` folder in use.
pub(crate) fn repo(scratch: &Scratch) -> PathBuf {
    let (repo, mut store, project) = initialized(scratch);
    let jace = Actor::human("jace");
    for n in 1..10 {
        let title = format!("issue {n}");
        store.create_issue(&jace, project, "task", &title).unwrap();
    }
    fs::create_dir(repo.join(".changeset")).unwrap();
    fs::write(repo.join(".changeset/README.md"), "---\na: major\n---\n").unwrap();
    fs::write(repo.join(".changeset/_notes.md"), "---\na: major\n---\n").unwrap();
    repo
}

/// Commits everything in the working tree with `body`.
pub(crate) fn save(scratch: &Scratch, repo: &Path, body: &str) -> String {
    git(scratch, repo, &["add", "--all"]);
    let message = format!("feat: a change\n\n{body}");
    let commit = ["commit", "--quiet", "--allow-empty", "-m", &message];
    git(scratch, repo, &commit);
    let head = git(scratch, repo, &["rev-parse", "HEAD"]);
    text(&head.stdout).trim().to_owned()
}

pub(crate) fn bump(repo: &Path, name: &str, frontmatter: &str) {
    let text = format!("---\n{frontmatter}---\n\nz: major\n");
    fs::write(repo.join(".changeset").join(name), text).unwrap();
}

pub(crate) fn consume(repo: &Path, names: &[&str]) {
    for name in names {
        fs::remove_file(repo.join(".changeset").join(name)).unwrap();
    }
}

/// What the newest commit naming `key` ships, the text under it, and the
/// warnings.
fn ships(scratch: &Scratch, at: &Path, key: &str) -> (Value, String, Value) {
    let out = tm(scratch, at, &["--json", "show", key, "--dev"]);
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let said = text(&tm(scratch, at, &["show", key, "--dev"]).stdout);
    let commits = said.split_once("\nCommits (").unwrap().1;
    let under = commits.lines().nth(2).unwrap_or_default().trim().to_owned();
    let ships = doc["data"]["dev"]["commits"][0]["ships"].clone();
    let mut warnings = doc["warnings"].clone();
    // The fixtures have no remote.
    let local = |warning: &Value| warning.as_str().unwrap().starts_with("scanned local main");
    warnings.as_array_mut().unwrap().retain(|one| !local(one));
    (ships, under, warnings)
}

fn component(name: &str, level: &str, state: &str, release: Option<&str>) -> Value {
    json!({ "component": name, "level": level, "state": state, "release": release })
}

#[test]
fn an_issue_says_which_release_of_each_component_it_shipped_in() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    let tag = |name: &str| git(&scratch, &repo, &["tag", "-a", "-m", name, name]);
    save(&scratch, &repo, "");
    tag("a@0.1.0");

    bump(&repo, "one.md", "a: minor\n\"@x/b\": patch\n");
    save(&scratch, &repo, "Closes TM-1");
    bump(&repo, "two.md", "a: none\n");
    save(&scratch, &repo, "Closes TM-2");
    save(&scratch, &repo, "Closes TM-3");
    bump(&repo, "four-too.md", "a: patch\n");
    bump(&repo, "four.md", "a: major\nc: none\n");
    // Edited, not added: TM-1's still.
    bump(&repo, "one.md", "a: minor\n\"@x/b\": patch\nd: major\n");
    save(&scratch, &repo, "Closes TM-4");
    consume(&repo, &["one.md", "two.md", "four.md", "four-too.md"]);
    save(&scratch, &repo, "");
    tag("a@1.0.0-rc.1");
    save(&scratch, &repo, "");
    tag("a@1.0.0");
    save(&scratch, &repo, "");
    tag("a@1.0.1");
    bump(&repo, "five.md", "a: patch\n'@x/b': minor\n");
    save(&scratch, &repo, "Closes TM-5");

    let (one, said, warnings) = ships(&scratch, &repo, "TM-1");
    let gone = component("@x/b", "patch", "gone", None);
    let shipped = component("a", "minor", "released", Some("a@1.0.0"));
    let expected = json!({ "bump_files": 1, "unread": 0, "components": [gone, shipped] });
    assert_eq!(one, expected);
    let untagged = "ships in a@1.0.0; no Release here shipped it, and its bump file is gone or names it no more: \
                    @x/b (patch); git fetch --tags may bring one";
    assert_eq!(said, untagged);
    assert_eq!(warnings, json!([]));

    let (two, said, _) = ships(&scratch, &repo, "TM-2");
    assert_eq!(
        two,
        json!({ "bump_files": 1, "unread": 0, "components": [] })
    );
    assert_eq!(said, "its bump file releases nothing");
    let (three, said, _) = ships(&scratch, &repo, "TM-3");
    assert_eq!(
        three,
        json!({ "bump_files": 0, "unread": 0, "components": [] })
    );
    assert_eq!(said, "no bump file in this commit");

    let (four, said, _) = ships(&scratch, &repo, "TM-4");
    let highest = component("a", "major", "released", Some("a@1.0.0"));
    assert_eq!(
        four,
        json!({ "bump_files": 2, "unread": 0, "components": [highest] })
    );
    assert_eq!(said, "ships in a@1.0.0");

    let (five, said, _) = ships(&scratch, &repo, "TM-5");
    let waiting = [
        component("@x/b", "minor", "waiting", None),
        component("a", "patch", "waiting", None),
    ];
    assert_eq!(
        five,
        json!({ "bump_files": 1, "unread": 0, "components": waiting })
    );
    assert_eq!(said, "not released yet: @x/b (minor), a (patch)");
}

#[test]
fn plain_version_tags_are_the_one_components_whatever_git_is_set_to() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    bump(&repo, "one.md", "a: patch\n");
    // Git quotes this name in a diff, and ends it with a tab.
    bump(&repo, "two café.md", "a: minor\n");
    fs::create_dir(repo.join(".changeset/old")).unwrap();
    bump(&repo, "old/three.md", "a: major\n");
    bump(&repo, "config.json", "a: major\n");
    save(&scratch, &repo, "Closes TM-1");
    consume(&repo, &["one.md", "two café.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "v0.2.0"]);
    // A branch named like the tag must not hide it.
    git(&scratch, &repo, &["branch", "v0.2.0", "HEAD~1"]);
    save(&scratch, &repo, "Closes TM-2");
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("color.ui", "always"),
        ("diff.changed.textconv", "false"),
        ("diff.relative", "true"),
        ("log.showRoot", "false"),
        ("tag.sort", "-version:refname"),
    ] {
        git(&scratch, &repo, &["config", key, value]);
    }
    let attributes = repo.join(".git/info/attributes");
    fs::create_dir_all(attributes.parent().unwrap()).unwrap();
    fs::write(attributes, "one.md diff=changed\ntwo*.md -diff\n").unwrap();
    // tm.toml may sit below the repo's root.
    fs::create_dir_all(repo.join("deep/.config")).unwrap();
    let config = ".config/tm.toml";
    fs::copy(repo.join(config), repo.join("deep").join(config)).unwrap();
    for at in [&repo, &repo.join("deep")] {
        let (one, said, warnings) = ships(&scratch, at, "TM-1");
        let shipped = component("a", "minor", "released", Some("v0.2.0"));
        assert_eq!(
            one,
            json!({ "bump_files": 2, "unread": 0, "components": [shipped] })
        );
        assert_eq!(said, "ships in v0.2.0");
        assert_eq!(warnings, json!([]));
    }

    // In a clone cut short, git shows its first commit adding every file.
    let head = git(&scratch, &repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join(".git/shallow"), &head.stdout).unwrap();
    let (two, _, warnings) = ships(&scratch, &repo, "TM-2");
    assert_eq!(two, Value::Null);
    assert!(
        warnings.to_string().contains("no Release is named"),
        "{warnings}"
    );
}

#[test]
fn a_merge_that_keeps_its_commits_ships_the_bump_file_apart_from_the_closes_line() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["switch", "--quiet", "-c", "work"]);
    bump(&repo, "one.md", "a: minor\n");
    save(&scratch, &repo, "Refs TM-1");
    save(&scratch, &repo, "Closes TM-2");
    git(&scratch, &repo, &["switch", "--quiet", "main"]);
    let merge = ["merge", "--quiet", "--no-ff", "-m", "merge work", "work"];
    git(&scratch, &repo, &merge);
    consume(&repo, &["one.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "v0.1.0"]);
    let (one, _, _) = ships(&scratch, &repo, "TM-1");
    assert_eq!(one["components"][0]["release"], "v0.1.0");
    // Said of the commit alone: the file is in another one.
    let (_, said, _) = ships(&scratch, &repo, "TM-2");
    assert_eq!(said, "no bump file in this commit");

    // A merge adds what it merges.
    git(&scratch, &repo, &["switch", "--quiet", "-c", "more"]);
    bump(&repo, "two.md", "a: minor\n");
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["switch", "--quiet", "main"]);
    let merge = [
        "merge",
        "--quiet",
        "--no-ff",
        "-m",
        "merge more\n\nCloses TM-3",
        "more",
    ];
    git(&scratch, &repo, &merge);
    let (_, said, _) = ships(&scratch, &repo, "TM-3");
    assert_eq!(said, "not released yet: a (minor)");
}

#[test]
fn what_cannot_be_read_is_told_and_a_repo_without_bump_files_says_nothing() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    bump(&repo, "one.md", "a: huge\n");
    let commit = save(&scratch, &repo, "Closes TM-1");
    let (one, said, warnings) = ships(&scratch, &repo, "TM-1");
    assert_eq!(
        one,
        json!({ "bump_files": 1, "unread": 1, "components": [] })
    );
    assert_eq!(said, "bump files that cannot be read: 1 of 1");
    let unread = format!("{}: cannot read its bump file one.md", &commit[..7]);
    assert_eq!(warnings[0], unread);

    bump(&repo, "two.md", "a: minor\n");
    save(&scratch, &repo, "Closes TM-2");
    fs::create_dir_all(repo.join(".git/refs/tags")).unwrap();
    let missing = "a Release may be missing, since git ";
    let unknown = "unknown, since git cannot read a tag or a bump file: a (minor)";
    // The second names an object the repo does not have, which git passes
    // over in silence.
    for tag in ["damaged", "1111111111111111111111111111111111111111\n"] {
        fs::write(repo.join(".git/refs/tags/v0.1.0"), tag).unwrap();
        let (two, said, warnings) = ships(&scratch, &repo, "TM-2");
        assert_eq!(two["components"][0]["state"], "unknown");
        assert_eq!(said, unknown);
        let told = warnings[0].as_str().unwrap();
        assert!(told.starts_with(missing), "{warnings}");
        let told = warnings.as_array().unwrap().len();
        assert_eq!(told, 1, "told once: {warnings}");
    }
    fs::remove_file(repo.join(".git/refs/tags/v0.1.0")).unwrap();

    // A tag object whose commit is missing.
    let lost = git(
        &scratch,
        &repo,
        &["commit-tree", "-m", "lost", "HEAD^{tree}"],
    );
    let lost = text(&lost.stdout).trim().to_owned();
    git(&scratch, &repo, &["tag", "-a", "-m", "x", "v0.1.0", &lost]);
    let objects = repo.join(".git/objects");
    fs::remove_file(objects.join(&lost[..2]).join(&lost[2..])).unwrap();
    assert_eq!(ships(&scratch, &repo, "TM-2").1, unknown);
    fs::remove_file(repo.join(".git/refs/tags/v0.1.0")).unwrap();

    git(&scratch, &repo, &["switch", "--quiet", "-c", "feat/tm-3"]);
    bump(&repo, "three.md", "a: minor\n");
    save(&scratch, &repo, "Closes TM-3");
    assert_eq!(ships(&scratch, &repo, "TM-3").0, Value::Null, "not merged");
    git(&scratch, &repo, &["switch", "--quiet", "main"]);

    fs::remove_dir_all(repo.join(".changeset")).unwrap();
    save(&scratch, &repo, "Closes TM-4");
    let (four, said, warnings) = ships(&scratch, &repo, "TM-4");
    assert_eq!((four, said.as_str()), (Value::Null, ""));
    assert_eq!(warnings, json!([]));
}

#[test]
fn each_commit_of_an_issue_tells_every_outcome_of_its_bump_files() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    save(&scratch, &repo, "");
    bump(&repo, "a1.md", "a: huge\n");
    bump(&repo, "a2.md", "a: patch\nb: patch\n");
    bump(&repo, "a3.md", "c: patch\n");
    save(&scratch, &repo, "Refs TM-1");
    consume(&repo, &["a2.md"]);
    save(&scratch, &repo, "");
    git(&scratch, &repo, &["tag", "a@1.0.0"]);
    git(&scratch, &repo, &["tag", "b@1.0.0"]);
    // Its bump file is still there, so this is not the Release of it.
    git(&scratch, &repo, &["tag", "c@1.0.0"]);
    save(&scratch, &repo, "Closes TM-1");
    // What waits is read from the default branch, not from HEAD.
    git(&scratch, &repo, &["switch", "--quiet", "-c", "side"]);
    consume(&repo, &["a3.md"]);
    save(&scratch, &repo, "");

    let out = tm(&scratch, &repo, &["show", "TM-1", "--dev"]);
    let said = text(&out.stdout);
    for line in [
        "no bump file in this commit",
        "ships in a@1.0.0, b@1.0.0; not released yet: c (patch); \
         bump files that cannot be read: 1 of 3",
    ] {
        assert!(said.contains(line), "{said}");
    }
    let out = tm(&scratch, &repo, &["--json", "show", "TM-1", "--dev"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let dev = &doc["data"]["dev"];
    assert_eq!(dev["partial"], true);
    let shipped = component("a", "patch", "released", Some("a@1.0.0"));
    let mut told = dev["commits"].as_array().unwrap().iter();
    assert!(told.any(|commit| commit["ships"]["components"][0] == shipped));
}

#[test]
fn a_component_waits_only_while_its_bump_file_still_names_it() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    for (gone, kept) in [("a1.md", "a2.md"), ("a2.md", "a1.md")] {
        bump(&repo, "a1.md", "a: major\n");
        bump(&repo, "a2.md", "a: patch\n");
        save(&scratch, &repo, "Closes TM-1");
        consume(&repo, &[gone]);
        save(&scratch, &repo, "");
        let (_, said, _) = ships(&scratch, &repo, "TM-1");
        assert_eq!(said, "not released yet: a (major)", "{kept} is left");
        consume(&repo, &[kept]);
        save(&scratch, &repo, "");
    }

    // One of its bump files is gone and the other cannot be read.
    for (gone, kept) in [("a1.md", "a2.md"), ("a2.md", "a1.md")] {
        bump(&repo, "a1.md", "a: minor\n");
        bump(&repo, "a2.md", "a: minor\n");
        save(&scratch, &repo, "Closes TM-5");
        consume(&repo, &[gone]);
        bump(&repo, kept, "a: huge\n");
        save(&scratch, &repo, "");
        let (five, _, _) = ships(&scratch, &repo, "TM-5");
        let known = component("a", "minor", "unknown", None);
        assert_eq!(five["components"], json!([known]), "{kept} is left");
        consume(&repo, &[kept]);
        save(&scratch, &repo, "");
    }

    // What the file says on the default branch now, and what is known by it.
    for (now, state, told) in [
        ("a: major\n", "waiting", 0),
        ("a: none\n", "gone", 0),
        // The name used again for another Component.
        ("b: minor\n", "gone", 0),
        ("a: huge\n", "unknown", 1),
    ] {
        bump(&repo, "one.md", "a: minor\n");
        save(&scratch, &repo, "Closes TM-2");
        bump(&repo, "one.md", now);
        save(&scratch, &repo, "");
        let (two, _, warnings) = ships(&scratch, &repo, "TM-2");
        let known = component("a", "minor", state, None);
        assert_eq!(two["components"], json!([known]), "{now}");
        assert_eq!(warnings.as_array().unwrap().len(), told, "{warnings}");
        consume(&repo, &["one.md"]);
        save(&scratch, &repo, "");
    }

    bump(&repo, "one.md", "b: minor\n");
    save(&scratch, &repo, "");
    fs::rename(
        repo.join(".changeset/one.md"),
        repo.join(".changeset/new.md"),
    )
    .unwrap();
    save(&scratch, &repo, "Closes TM-3");
    let (_, said, _) = ships(&scratch, &repo, "TM-3");
    assert_eq!(
        said, "not released yet: b (minor)",
        "a new name is a new file"
    );

    git(&scratch, &repo, &["config", "log.showRoot", "false"]);
    git(
        &scratch,
        &repo,
        &["checkout", "--quiet", "--orphan", "root"],
    );
    save(&scratch, &repo, "Closes TM-4");
    git(&scratch, &repo, &["branch", "-M", "main"]);
    let (_, said, _) = ships(&scratch, &repo, "TM-4");
    assert_eq!(
        said, "not released yet: b (minor)",
        "a commit with no parent"
    );
}

#[test]
fn a_bump_file_git_does_not_have_is_told_and_the_commits_stay_listed() {
    let scratch = Scratch::new();
    let repo = repo(&scratch);
    bump(&repo, "one.md", "a: minor\n");
    save(&scratch, &repo, "Closes TM-1");

    // A partial clone fetches what it lacks when asked, which tm must not.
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
    fs::create_dir(partial.join(".config")).unwrap();
    let config = ".config/tm.toml";
    fs::copy(repo.join(config), partial.join(config)).unwrap();
    let (_, said, _) = ships(&scratch, &partial, "TM-1");
    assert_eq!(said, "bump files that cannot be read: 1 of 1");

    let object = |name: &str| {
        let id = git(&scratch, &repo, &["rev-parse", name]);
        let id = text(&id.stdout).trim().to_owned();
        repo.join(".git/objects").join(&id[..2]).join(&id[2..])
    };
    let (blob, tree) = (object("HEAD:.changeset/one.md"), object("HEAD^{tree}"));
    fs::remove_file(blob).unwrap();
    let (_, said, warnings) = ships(&scratch, &repo, "TM-1");
    assert_eq!(said, "bump files that cannot be read: 1 of 1");
    assert_eq!(warnings.as_array().unwrap().len(), 1, "{warnings}");

    fs::remove_file(tree).unwrap();
    let (one, _, warnings) = ships(&scratch, &repo, "TM-1");
    assert_eq!(one, Value::Null);
    let told = warnings[0].as_str().unwrap();
    assert!(told.starts_with("no Release is named: git "), "{warnings}");
}
