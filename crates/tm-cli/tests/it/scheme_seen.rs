//! A Scheme changed outside tm is told once, by the next command someone
//! reads.

use std::fs;
use std::path::{Path, PathBuf};

use tm_core::Actor;
use tm_store::workspace::{RepoFile, Workspace};

use crate::support::{Scratch, fixture, initialized, text, tm};

const NOTICE: &str = "the Scheme changed since tm last read it here";

fn workspace_scheme(scratch: &Scratch, repo: &Path) -> PathBuf {
    let file = RepoFile::parse(&fs::read_to_string(repo.join(".config/tm.toml")).unwrap()).unwrap();
    Workspace::at(&scratch.home(), file.workspace)
        .dir
        .join("scheme.toml")
}

fn listed(scratch: &Scratch, dir: &Path) -> String {
    let out = tm(scratch, dir, &["list"]);
    assert!(out.status.success(), "{out:?}");
    text(&out.stderr)
}

/// A Workflow whose todo requires `area`, which a new chore lacks.
const REQUIRES_AREA: &str = "[fields.area]\ntype = \"number\"\n\n[workflows.flow]\nstart = \"todo\"\nstatuses = [\n  { id = \"todo\", category = \"todo\", requires = [\"area\"] },\n  { id = \"done\", category = \"done\" },\n]\n\n[types.chore]\nworkflow = \"flow\"\n";

fn chore_scheme(requires: &str) -> String {
    REQUIRES_AREA.replace("requires = [\"area\"]", &format!("requires = [{requires}]"))
}

#[test]
fn a_change_is_told_once_with_its_new_violations() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "chore", "--title", "t"],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(!listed(&scratch, &repo).contains(NOTICE));

    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    let first = listed(&scratch, &repo);
    assert!(
        first.contains(&format!(
            "{NOTICE}: 1 new Violation on 1 Issue; tm doctor lists them"
        )),
        "{first}"
    );
    assert!(!listed(&scratch, &repo).contains(NOTICE));
}

#[test]
fn a_change_no_resolved_scheme_shows_is_not_told() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    listed(&scratch, &repo);
    fs::write(&scheme, format!("# a comment\n{}", chore_scheme(""))).unwrap();
    let after = listed(&scratch, &repo);
    assert!(!after.contains(NOTICE), "{after}");
}

#[test]
fn the_heartbeat_leaves_the_notice_for_a_command_someone_reads() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    listed(&scratch, &repo);
    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    let beat = tm(&scratch, &repo, &["heartbeat"]);
    assert!(!text(&beat.stderr).contains(NOTICE), "{beat:?}");
    let after = listed(&scratch, &repo);
    assert!(after.contains(NOTICE), "{after}");
}

#[test]
fn each_command_someone_reads_tells_a_change_once() {
    let commands: [&[&str]; 14] = [
        &["list"],
        &["ready"],
        &["claims"],
        &["show", "TM-1"],
        &["show", "TM-999"],
        &["history", "TM-1"],
        &["doctor"],
        &["--json", "doctor"],
        &["export", "--dated"],
        &["prime"],
        &["--json", "prime"],
        &["next", "--peek"],
        &["sessions"],
        &["fix"],
    ];
    for command in commands {
        let scratch = Scratch::new();
        let (repo, store, _) = initialized(&scratch);
        drop(store);
        let scheme = workspace_scheme(&scratch, &repo);
        fs::write(&scheme, chore_scheme("")).unwrap();
        let out = tm(
            &scratch,
            &repo,
            &["create", "--type", "chore", "--title", "t"],
        );
        assert!(out.status.success(), "{out:?}");
        fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
        let out = tm(&scratch, &repo, command);
        let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
        let then = listed(&scratch, &repo);
        assert!(
            said.contains(NOTICE) != then.contains(NOTICE),
            "{command:?} told it {}, the next list {}",
            said.contains(NOTICE),
            then.contains(NOTICE),
        );
        assert!(said.contains(NOTICE), "{command:?} left it: {said}");
    }
}

#[test]
fn a_repo_scheme_change_is_told() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "task", "--title", "t"],
    );
    assert!(out.status.success(), "{out:?}");
    listed(&scratch, &repo);
    fs::create_dir_all(repo.join(".config/tm")).unwrap();
    let statuses = "  { id = \"todo\", category = \"todo\", requires = [\"area\"] },\n  { id = \"in_progress\", category = \"active\" },\n  { id = \"done\", category = \"done\" },\n  { id = \"cancelled\", category = \"cancelled\" },\n";
    fs::write(
        repo.join(".config/tm/scheme.toml"),
        format!(
            "[projects.TM.fields.area]\ntype = \"number\"\n\n[projects.TM.workflows.default]\nstart = \"todo\"\nstatuses = [\n{statuses}]\n"
        ),
    )
    .unwrap();
    let told = listed(&scratch, &repo);
    assert!(
        told.contains(&format!("{NOTICE}: 1 new Violation on 1 Issue")),
        "{told}"
    );
    assert!(!listed(&scratch, &repo).contains(NOTICE));
}

#[test]
fn a_damaged_record_is_replaced_rather_than_ending_the_notices() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "chore", "--title", "t"],
    );
    assert!(out.status.success(), "{out:?}");
    fs::write(scheme.with_file_name("schemes-seen.json"), "{not json").unwrap();
    assert!(!listed(&scratch, &repo).contains(NOTICE));
    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    let after = listed(&scratch, &repo);
    assert!(after.contains(NOTICE), "{after}");
}

#[test]
fn a_record_that_no_longer_resolves_or_reads_is_replaced() {
    for damage in [
        Damage::Resolves(r#"{"workspace":"[fields.x]\ntype = \"nope\"\n","repo":null}"#),
        Damage::Bytes(&[0xff, 0xfe, 0x00]),
    ] {
        let scratch = Scratch::new();
        let (repo, store, _) = initialized(&scratch);
        drop(store);
        let scheme = workspace_scheme(&scratch, &repo);
        fs::write(&scheme, chore_scheme("")).unwrap();
        let out = tm(
            &scratch,
            &repo,
            &["create", "--type", "chore", "--title", "t"],
        );
        assert!(out.status.success(), "{out:?}");
        let book = scheme.with_file_name("schemes-seen.json");
        match damage {
            Damage::Resolves(entry) => {
                let dir = fs::canonicalize(&repo).unwrap();
                let key = serde_json::to_string(dir.to_str().unwrap()).unwrap();
                fs::write(&book, format!("{{{key}:{entry}}}")).unwrap();
            }
            Damage::Bytes(bytes) => fs::write(&book, bytes).unwrap(),
        }
        assert!(!listed(&scratch, &repo).contains(NOTICE));
        fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
        let after = listed(&scratch, &repo);
        assert!(after.contains(NOTICE), "{damage:?}: {after}");
    }
}

#[test]
fn a_dated_export_that_fails_still_tells_the_change() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    let out = tm(&scratch, &repo, &["export", "--dated"]);
    assert!(out.status.success(), "{out:?}");
    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    let exports = scratch.home().join("exports");
    let lock = fs::read_dir(&exports)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(".lock");
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o444)).unwrap();
    let failed = tm(&scratch, &repo, &["export", "--dated"]);
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!failed.status.success(), "{failed:?}");
    assert!(text(&failed.stderr).contains(NOTICE), "{failed:?}");
}

#[test]
fn a_repo_mapping_no_project_is_told_why_until_its_change_can_be_checked() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "chore", "--title", "t"],
    );
    assert!(out.status.success(), "{out:?}");
    let file = repo.join(".config/tm.toml");
    let mapped = fs::read_to_string(&file).unwrap();
    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    // A Project the Workspace lacks leaves no Issues to check the change on.
    fs::write(
        &file,
        mapped.replace("project = \"TM\"", "project = \"ZZ\""),
    )
    .unwrap();
    let why = format!(
        "{NOTICE}; tm doctor cannot check it as this repo maps no Project the Workspace has"
    );
    for _ in 0..2 {
        let unchecked = tm(&scratch, &repo, &["list"]);
        assert!(text(&unchecked.stderr).contains(&why), "{unchecked:?}");
    }
    fs::write(&file, mapped).unwrap();
    let mapped_again = listed(&scratch, &repo);
    assert!(
        mapped_again.contains(&format!("{NOTICE}: 1 new Violation on 1 Issue")),
        "{mapped_again}"
    );
    assert!(!listed(&scratch, &repo).contains(NOTICE));
}

#[test]
fn a_change_that_cannot_be_checked_yet_is_told_once_it_can() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "chore", "--title", "t"],
    );
    assert!(out.status.success(), "{out:?}");
    // A store that cannot read its Issues leaves the change unchecked.
    let store = scheme.with_file_name("store.db");
    let saved = fs::read(&store).unwrap();
    let conn = rusqlite::Connection::open(&store).unwrap();
    conn.execute("UPDATE issues SET parent_id = x'00'", [])
        .unwrap();
    drop(conn);
    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    let unchecked = tm(&scratch, &repo, &["list"]);
    assert!(!text(&unchecked.stderr).contains(NOTICE), "{unchecked:?}");
    fs::write(&store, saved).unwrap();
    let after = listed(&scratch, &repo);
    assert!(
        after.contains(&format!("{NOTICE}: 1 new Violation on 1 Issue")),
        "{after}"
    );
}

#[test]
fn a_change_that_arrives_with_a_dropped_project_is_told() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let scheme = workspace_scheme(&scratch, &repo);
    fs::write(&scheme, chore_scheme("")).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "chore", "--title", "t"],
    );
    assert!(out.status.success(), "{out:?}");
    let file = repo.join(".config/tm.toml");
    let mapped = fs::read_to_string(&file).unwrap();
    let repo_scheme = repo.join(".config/tm/scheme.toml");
    fs::create_dir_all(repo_scheme.parent().unwrap()).unwrap();
    fs::write(
        &file,
        format!("{mapped}\n[[paths]]\nprefix = \"tui\"\nproject = \"TUI\"\n"),
    )
    .unwrap();
    fs::write(
        &repo_scheme,
        "[projects.TUI.fields.size]\ntype = \"number\"\n",
    )
    .unwrap();
    assert!(listed(&scratch, &repo).contains(NOTICE));
    fs::write(&file, mapped).unwrap();
    fs::remove_file(&repo_scheme).unwrap();
    fs::write(&scheme, chore_scheme("\"area\"")).unwrap();
    let after = listed(&scratch, &repo);
    assert!(
        after.contains(&format!("{NOTICE}: 1 new Violation on 1 Issue")),
        "{after}"
    );
}

#[test]
fn a_new_project_key_is_judged_by_the_tables_it_had() {
    let loosened = "[projects.TM.workflows.flow]\nstart = \"todo\"\nstatuses = [\n  { id = \"todo\", category = \"todo\" },\n  { id = \"done\", category = \"done\" },\n]\n";
    for moved in [false, true] {
        let scratch = Scratch::new();
        let (repo, mut store, project) = initialized(&scratch);
        store
            .rename_project(&Actor::human("jace"), project, Some("NEW"), None)
            .unwrap();
        drop(store);
        fs::write(workspace_scheme(&scratch, &repo), chore_scheme("\"area\"")).unwrap();
        let repo_scheme = repo.join(".config/tm/scheme.toml");
        fs::create_dir_all(repo_scheme.parent().unwrap()).unwrap();
        fs::write(&repo_scheme, loosened).unwrap();
        let out = tm(
            &scratch,
            &repo,
            &["create", "--type", "chore", "--title", "t"],
        );
        assert!(out.status.success(), "{out:?}");
        listed(&scratch, &repo);
        let file = repo.join(".config/tm.toml");
        let mapped = fs::read_to_string(&file).unwrap();
        fs::write(
            &file,
            mapped.replace("project = \"TM\"", "project = \"NEW\""),
        )
        .unwrap();
        if moved {
            fs::write(
                &repo_scheme,
                loosened.replace("projects.TM", "projects.NEW"),
            )
            .unwrap();
        } else {
            fs::remove_file(&repo_scheme).unwrap();
        }
        let after = listed(&scratch, &repo);
        if moved {
            assert!(!after.contains(NOTICE), "{after}");
        } else {
            assert!(
                after.contains(&format!("{NOTICE}: 1 new Violation on 1 Issue")),
                "{after}"
            );
        }
    }
}

#[test]
fn an_empty_project_table_is_no_change() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    listed(&scratch, &repo);
    fs::create_dir_all(repo.join(".config/tm")).unwrap();
    fs::write(repo.join(".config/tm/scheme.toml"), "[projects.TM]\n").unwrap();
    let after = listed(&scratch, &repo);
    assert!(!after.contains(NOTICE), "{after}");
}

#[derive(Debug, Clone, Copy)]
enum Damage {
    /// An entry whose Workspace text no longer resolves.
    Resolves(&'static str),
    /// A book that is not text.
    Bytes(&'static [u8]),
}

#[test]
fn checkouts_sharing_a_workspace_each_keep_their_own() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let other = fixture(&scratch, "other");
    fs::create_dir_all(other.join(".config")).unwrap();
    fs::copy(repo.join(".config/tm.toml"), other.join(".config/tm.toml")).unwrap();
    fs::create_dir_all(repo.join(".config/tm")).unwrap();
    fs::write(
        repo.join(".config/tm/scheme.toml"),
        "[projects.TM.fields.area]\ntype = \"number\"\n",
    )
    .unwrap();
    for dir in [&repo, &other, &repo, &other] {
        let said = listed(&scratch, dir);
        assert!(!said.contains(NOTICE), "{}: {said}", dir.display());
    }
}
