//! `tm`'s questions to a person, driven at a pseudo-terminal.

use std::path::{Path, PathBuf};

use rexpect::process::WaitStatus;
use rexpect::session::PtySession;
use tm_store::Store;
use tm_store::workspace::{BranchPrefix, RepoFile, Workspace};
use uuid::Uuid;

use crate::support::{Scratch, fixture, git, initialized, jace, tm, tm_pty};

/// `tm` at a terminal on another machine: the same repo, `home` as `TM_HOME`.
fn elsewhere(scratch: &Scratch, home: &Path, repo: &Path, args: &[&str]) -> PtySession {
    let mut command = jace(scratch, repo, args);
    command.env("TM_HOME", home);
    rexpect::session::spawn_command(command, Some(10_000)).unwrap()
}

/// A mapped repo with one Issue, and its export saved under `name`.
fn exported(scratch: &Scratch, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let (repo, _store, _) = initialized(scratch);
    let out = tm(
        scratch,
        &repo,
        &["create", "--type", "task", "--title", "kept"],
    );
    assert!(out.status.success(), "{out:?}");
    let out = tm(scratch, &repo, &["export"]);
    assert!(out.status.success(), "{out:?}");
    let file = scratch.0.join(name);
    std::fs::write(&file, &out.stdout).unwrap();
    (repo, file)
}

const PRESET: &str = "Preset (Enter for tm's built-in types and Statuses): ";

fn answer_preset(tm: &mut PtySession, typed: &str) {
    tm.exp_string(PRESET).unwrap();
    tm.send_line(typed).unwrap();
}

/// Asserts `tm` exited with `code`.
fn exited(tm: &PtySession, code: i32) {
    let status = tm.process().wait().unwrap();
    assert!(
        matches!(status, WaitStatus::Exited(_, c) if c == code),
        "{status:?}"
    );
}

/// Asserts no repo file and no Workspace exist.
fn nothing_written(scratch: &Scratch, repo: &Path) {
    assert!(!repo.join(".config/tm.toml").exists());
    let workspaces = scratch.home().join("workspaces");
    let made = std::fs::read_dir(&workspaces).map_or(0, Iterator::count);
    assert_eq!(made, 0, "no Workspace in {}", workspaces.display());
}

#[test]
fn an_agent_at_a_terminal_is_not_asked() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let mut command = jace(&scratch, &repo, &["init"]);
    command.env("TM_AGENT", "claude");
    let mut tm = rexpect::session::spawn_command(command, Some(10_000)).unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(rest.contains("not written: confirm with --yes"), "{rest}");
    assert!(!rest.contains("[y/N]"), "{rest}");
    exited(&tm, 1);
    nothing_written(&scratch, &repo);
}

#[test]
fn enter_takes_the_suggested_key_and_name() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let mut tm = tm_pty(&scratch, &repo, &["init"]);
    tm.exp_string("Project key [REP]: ").unwrap();
    tm.send_line("").unwrap();
    tm.exp_string("Project name [repo]: ").unwrap();
    tm.send_line("").unwrap();
    answer_preset(&mut tm, "");
    tm.exp_string("+project = \"REP\"").unwrap();
    tm.exp_string("Write .config/tm.toml? [y/N] ").unwrap();
    tm.send_line("y").unwrap();
    tm.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    exited(&tm, 0);
    assert!(
        rest.contains("Commit .config/tm.toml and AGENTS.md"),
        "{rest}"
    );
    let file =
        RepoFile::parse(&std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap()).unwrap();
    assert_eq!(file.project, "REP");
    let agents = std::fs::read_to_string(repo.join("AGENTS.md")).unwrap();
    assert!(agents.starts_with("agents\n"), "{agents}");
    assert!(
        agents.contains("tm guide"),
        "a yes adds tm's lines: {agents}"
    );
    assert!(!repo.join(".config/tm").exists(), "no Preset, no Scheme");
}

#[test]
fn a_preset_chosen_at_init_is_the_projects_scheme_and_views() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let mut pty = tm_pty(&scratch, &repo, &["init", "--key", "ops", "--name", "repo"]);
    answer_preset(&mut pty, "kanban");
    pty.exp_string("\"kanban\" is not a Preset").unwrap();
    answer_preset(&mut pty, "2");
    pty.exp_string("+[projects.OPS.workflows.software]")
        .unwrap();
    pty.exp_string("+name = \"Board\"").unwrap();
    pty.exp_string("Write .config/tm/scheme.toml and .config/tm.toml? [y/N] ")
        .unwrap();
    pty.send_line("y").unwrap();
    pty.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    pty.send_line("n").unwrap();
    let rest = pty.exp_eof().unwrap();
    exited(&pty, 0);
    assert!(
        rest.contains("Commit .config/tm/scheme.toml and .config/tm.toml\r\n"),
        "{rest}"
    );

    let repo_file = std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap();
    let views = RepoFile::parse(&repo_file).unwrap().views;
    let views: Vec<(&str, &str, Vec<&str>)> = (views.iter())
        .map(|view| {
            let columns = view.columns.iter().map(|column| column.status.as_str());
            (view.name.as_str(), view.filter.as_str(), columns.collect())
        })
        .collect();
    assert_eq!(
        views,
        [
            (
                "Board",
                "",
                vec!["todo", "in_progress", "in_review", "done"]
            ),
            ("Backlog", "category:triage", vec![]),
        ]
    );
    let run = |args: &[&str]| tm(&scratch, &repo, args);
    assert!(
        run(&["create", "--type", "bug", "--title", "b"])
            .status
            .success()
    );
    for (args, refused) in [
        (
            &["move", "OPS-1", "done"][..],
            "status cannot go from todo to done",
        ),
        (&["start", "OPS-1"], "still its type's Description template"),
        (
            &["create", "--type", "spike", "--title", "s"],
            "type is not a type",
        ),
    ] {
        let out = run(args);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success() && said.contains(refused), "{said}");
    }
}

#[test]
fn the_minimal_preset_takes_a_bd_export_with_types_it_lacks() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    std::fs::create_dir(repo.join(".beads")).unwrap();
    let beads = scratch.0.join("beads.jsonl");
    std::fs::write(
        &beads,
        "{\"id\": \"b-1\", \"title\": \"one\", \"issue_type\": \"feature\"}\n",
    )
    .unwrap();
    let mut pty = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    answer_preset(&mut pty, "minimal");
    pty.exp_string("Path to a bd export to import (Enter to skip): ")
        .unwrap();
    pty.send_line(beads.to_str().unwrap()).unwrap();
    pty.exp_string("? [y/N] ").unwrap();
    pty.send_line("y").unwrap();
    pty.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    pty.send_line("n").unwrap();
    pty.exp_eof().unwrap();
    exited(&pty, 0);

    let shown = tm(&scratch, &repo, &["show", "TM-1"]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(shown.contains("\ntype: task\n"), "{shown}");
    assert!(shown.contains("labels: beads-type:feature\n"), "{shown}");
    let moved = tm(&scratch, &repo, &["move", "TM-1", "triage"]);
    let said = String::from_utf8_lossy(&moved.stderr).into_owned();
    assert!(
        said.contains("one of: todo, in_progress, done, cancelled"),
        "a category the Workflow lacks lists its Statuses: {said}"
    );
}

#[test]
fn a_preset_is_not_written_through_a_link_made_while_tm_asks() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let outside = scratch.0.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let mut pty = install_minimal(&scratch, &repo, || {
        std::fs::create_dir(repo.join(".config")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".config/tm")).unwrap();
    });
    let rest = pty.exp_eof().unwrap();
    assert!(rest.contains(".config/tm is a symlink"), "{rest}");
    exited(&pty, 1);
    nothing_written(&scratch, &repo);
}

/// Answers `init` with the Minimal Preset and a yes, `meanwhile` run while
/// it waits for that yes.
fn install_minimal(scratch: &Scratch, repo: &Path, meanwhile: impl FnOnce()) -> PtySession {
    let mut pty = tm_pty(scratch, repo, &["init", "--key", "TM", "--name", "repo"]);
    answer_preset(&mut pty, "1");
    pty.exp_string("? [y/N] ").unwrap();
    meanwhile();
    pty.send_line("y").unwrap();
    pty.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    pty.send_line("n").unwrap();
    pty
}

#[test]
fn a_scheme_written_before_the_repo_file_fails_is_removed() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    std::fs::create_dir(repo.join(".config")).unwrap();
    std::fs::write(repo.join(".config/TM.toml"), "old\n").unwrap();
    git(&scratch, &repo, &["add", ".config/TM.toml"]);
    std::fs::remove_dir_all(repo.join(".config")).unwrap();
    let mut pty = install_minimal(&scratch, &repo, || {});
    let rest = pty.exp_eof().unwrap();
    exited(&pty, 1);
    assert!(rest.contains(".config/tm.toml"), "{rest}");
    assert!(!repo.join(".config").exists(), "{rest}");
    nothing_written(&scratch, &repo);
}

#[test]
fn a_preset_is_refused_where_its_directory_is_spelled_in_another_case() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    std::fs::create_dir_all(repo.join(".config/TM")).unwrap();
    let mut pty = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    answer_preset(&mut pty, "1");
    if !repo.join(".config/tm").exists() {
        // A case-sensitive disk holds both.
        pty.exp_string("? [y/N] ").unwrap();
        return;
    }
    let rest = pty.exp_eof().unwrap();
    assert!(
        rest.contains("holds a tm spelled in another case"),
        "{rest}"
    );
    exited(&pty, 1);
    nothing_written(&scratch, &repo);
}

#[test]
fn a_preset_that_cannot_be_written_leaves_nothing_behind() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    std::fs::write(repo.join(".gitignore"), ".config/tm/\n").unwrap();
    let mut pty = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    answer_preset(&mut pty, "1");
    let rest = pty.exp_eof().unwrap();
    assert!(
        rest.contains("git ignores .config/tm/scheme.toml"),
        "{rest}"
    );
    exited(&pty, 1);
    nothing_written(&scratch, &repo);

    std::fs::remove_file(repo.join(".gitignore")).unwrap();
    let mut pty = install_minimal(&scratch, &repo, || {
        std::fs::create_dir_all(repo.join(".config/tm")).unwrap();
        std::fs::write(repo.join(".config/tm/scheme.toml"), "# theirs\n").unwrap();
    });
    pty.exp_eof().unwrap();
    exited(&pty, 1);
    nothing_written(&scratch, &repo);
    let kept = std::fs::read_to_string(repo.join(".config/tm/scheme.toml")).unwrap();
    assert_eq!(kept, "# theirs\n", "one that appeared meanwhile is kept");

    let mut pty = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    let asked = pty.exp_string("Write .config/tm.toml? [y/N] ").unwrap();
    assert!(
        !asked.contains("Preset"),
        "a repo with a Scheme is offered none"
    );
}

const KEEP: &str = "Preset (Enter to keep the types and Statuses TM has): ";

/// Runs `init` in the mapped `repo`, choosing `preset`, and returns what
/// came before the question that writes `files`, with the session waiting on
/// its answer.
fn choose_in_mapped(
    scratch: &Scratch,
    repo: &Path,
    preset: &str,
    files: &str,
) -> (String, PtySession) {
    let mut pty = tm_pty(scratch, repo, &["init"]);
    pty.exp_string(KEEP).unwrap();
    pty.send_line(preset).unwrap();
    let shown = pty.exp_string(&format!("Write {files}? [y/N] ")).unwrap();
    (shown, pty)
}

fn finish(pty: &mut PtySession, answer: &str) -> String {
    pty.send_line(answer).unwrap();
    pty.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    pty.send_line("n").unwrap();
    pty.exp_eof().unwrap()
}

const BOTH: &str = ".config/tm/scheme.toml and .config/tm.toml";

#[test]
fn a_mapped_repo_is_shown_what_a_preset_breaks_and_keeps_its_own_view() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    for issue_type in ["spike", "task"] {
        let made = tm(
            &scratch,
            &repo,
            &["create", "--type", issue_type, "--title", "one"],
        );
        assert!(made.status.success(), "{made:?}");
    }
    let path = repo.join(".config/tm.toml");
    let mine = format!(
        "{}\n# Mine.\n[[views]]\nname = \"Board\"\nfilter = \"label:x\"\n",
        std::fs::read_to_string(&path).unwrap()
    );
    std::fs::write(&path, &mine).unwrap();

    let (shown, mut pty) = choose_in_mapped(&scratch, &repo, "jira-style", BOTH);
    assert!(
        shown.contains("makes 1 Issue non-conforming") && shown.contains("spike, which TM-1 is"),
        "{shown}"
    );
    assert!(
        shown.contains("View \"Board\" is left out: .config/tm.toml already has"),
        "{shown}"
    );
    let rest = finish(&mut pty, "n");
    exited(&pty, 0);
    assert!(rest.contains(&format!("{BOTH} not written")), "{rest}");
    assert!(!repo.join(".config/tm").exists());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), mine);

    let (_, mut pty) = choose_in_mapped(&scratch, &repo, "jira-style", BOTH);
    let rest = finish(&mut pty, "y");
    exited(&pty, 0);
    assert!(rest.contains(&format!("Wrote {BOTH}\r\n")), "{rest}");
    assert!(rest.contains(&format!("Commit {BOTH}\r\n")), "{rest}");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.starts_with(&mine), "{written}");
    let views = RepoFile::parse(&written).unwrap().views;
    assert!(views.iter().all(|view| view.project.is_none()), "{views:?}");
    let views: Vec<_> = (views.iter())
        .map(|view| (view.name.as_str(), view.filter.as_str()))
        .collect();
    assert_eq!(
        views,
        [("Board", "label:x"), ("Backlog", "category:triage")]
    );
    let doctor = tm(&scratch, &repo, &["doctor"]);
    let said = format!("{doctor:?}");
    assert!(said.contains("TM-1") && !said.contains("TM-2"), "{said}");
    assert!(
        !said.contains("the Scheme changed since"),
        "the person was shown it: {said}"
    );

    let mut pty = tm_pty(&scratch, &repo, &["init"]);
    let asked = pty.exp_string("Add tm's lines to AGENTS.md?").unwrap();
    assert!(!asked.contains("Preset"), "{asked}");
}

/// A mapped repo, its repo file and its Workspace's directory.
fn mapped(scratch: &Scratch) -> (PathBuf, PathBuf, PathBuf) {
    let (repo, _store, _) = initialized(scratch);
    let path = repo.join(".config/tm.toml");
    let file = RepoFile::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let workspace = Workspace::at(&scratch.home(), file.workspace).dir;
    (repo, path, workspace)
}

const SCHEME: &str = ".config/tm/scheme.toml";
const NO_SPIKE: &str = "[remove]\ntypes = [\"spike\"]\n";

#[test]
fn minimal_changes_only_the_scheme_file_of_a_mapped_repo() {
    let scratch = Scratch::new();
    let (repo, path, _) = mapped(&scratch);
    let before = std::fs::read_to_string(&path).unwrap();
    let (_, mut pty) = choose_in_mapped(&scratch, &repo, "1", SCHEME);
    let rest = finish(&mut pty, "y");
    exited(&pty, 0);
    assert!(rest.contains(&format!("Commit {SCHEME}\r\n")), "{rest}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

/// Each change made while tm asks stops the write, naming what changed, with
/// no Scheme file left behind.
#[test]
fn what_changed_while_tm_asks_stops_a_mapped_repos_preset() {
    type Meanwhile = fn(&Path, &Path);
    let remap: Meanwhile = |path, _| {
        let text = std::fs::read_to_string(path).unwrap();
        std::fs::write(path, text.replace("\"TM\"", "\"WEB\"")).unwrap();
    };
    let rescheme: Meanwhile = |_, workspace| {
        std::fs::write(workspace.join("scheme.toml"), NO_SPIKE).unwrap();
    };
    let link: Meanwhile = |path, _| {
        let real = path.with_file_name("real.toml");
        std::fs::rename(path, &real).unwrap();
        std::os::unix::fs::symlink(real, path).unwrap();
    };
    let link_dir: Meanwhile = |path, workspace| {
        std::os::unix::fs::symlink(workspace, path.with_file_name("tm")).unwrap();
    };
    for (preset, files, meanwhile, why) in [
        ("1", SCHEME, remap, "tm.toml changed after tm asked"),
        ("2", BOTH, remap, "tm.toml changed after tm asked"),
        ("1", SCHEME, rescheme, "Workspace's Scheme file changed"),
        ("2", BOTH, link, "is a symlink, so tm leaves it alone"),
        ("1", SCHEME, link_dir, ".config/tm is a symlink"),
    ] {
        let scratch = Scratch::new();
        let (repo, path, workspace) = mapped(&scratch);
        let (_, mut pty) = choose_in_mapped(&scratch, &repo, preset, files);
        meanwhile(&path, &workspace);
        let after = std::fs::read_to_string(&path).unwrap();
        let linked = path.is_symlink();
        pty.send_line("y").unwrap();
        let rest = pty.exp_eof().unwrap();
        exited(&pty, 1);
        assert!(rest.contains(why), "{why}: {rest}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after, "{why}");
        assert_eq!(path.is_symlink(), linked, "{why}");
        assert!(!repo.join(SCHEME).exists(), "{why}: {rest}");
    }
}

#[test]
fn a_repo_file_tm_may_not_change_keeps_its_views_and_gets_the_scheme() {
    for (link, why) in [(true, "is a symlink"), (false, "is read-only")] {
        let scratch = Scratch::new();
        let (repo, path, _) = mapped(&scratch);
        let before = std::fs::read_to_string(&path).unwrap();
        if link {
            let real = path.with_file_name("real.toml");
            std::fs::rename(&path, &real).unwrap();
            std::os::unix::fs::symlink(real, &path).unwrap();
        } else {
            let mut mode = std::fs::metadata(&path).unwrap().permissions();
            mode.set_readonly(true);
            std::fs::set_permissions(&path, mode).unwrap();
        }
        let (shown, mut pty) = choose_in_mapped(&scratch, &repo, "2", SCHEME);
        assert!(shown.contains(why), "{shown}");
        finish(&mut pty, "y");
        exited(&pty, 0);
        assert_eq!(path.is_symlink(), link);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(repo.join(SCHEME).exists());
    }
}

/// Where no Preset can be written, `init` says why and finishes.
#[test]
fn a_mapped_repo_that_can_take_no_preset_is_not_asked() {
    type Setup = fn(&Path, &Path);
    let broken: Setup = |_, workspace| {
        std::fs::write(workspace.join("scheme.toml"), "types = [\n").unwrap();
    };
    let ignored: Setup = |repo, _| {
        std::fs::write(repo.join(".gitignore"), ".config/tm/\n").unwrap();
    };
    let file: Setup = |repo, _| std::fs::write(repo.join(".config/tm"), "").unwrap();
    for (setup, why) in [
        (broken, "scheme.toml:1"),
        (ignored, "git ignores .config/tm/scheme.toml"),
        (file, ".config/tm is not a directory"),
    ] {
        let scratch = Scratch::new();
        let (repo, _, workspace) = mapped(&scratch);
        setup(&repo, &workspace);
        let mut pty = tm_pty(&scratch, &repo, &["init"]);
        let asked = pty.exp_string("Add tm's lines to AGENTS.md?").unwrap();
        assert!(!asked.contains("Preset (Enter"), "{why}: {asked}");
        pty.send_line("n").unwrap();
        let rest = pty.exp_eof().unwrap();
        exited(&pty, 0);
        assert!(
            rest.contains(why) && rest.contains("no Preset is offered until that is put right"),
            "{why}: {rest}"
        );
    }
}

#[test]
fn a_repo_file_below_the_git_root_gets_its_projects_preset_beside_it() {
    let scratch = Scratch::new();
    let (repo, mut store, _) = initialized(&scratch);
    store
        .create_project(&tm_core::Actor::human("jace"), "WEB", "web")
        .unwrap();
    drop(store);
    let app = repo.join("app");
    std::fs::create_dir_all(app.join("web")).unwrap();
    let mapped = std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap();
    std::fs::remove_dir_all(repo.join(".config")).unwrap();
    std::fs::write(
        app.join(".tm.toml"),
        format!("{mapped}\n[[paths]]\nprefix = \"web\"\nproject = \"WEB\"\n"),
    )
    .unwrap();
    let mut pty = tm_pty(&scratch, &app.join("web"), &["init"]);
    pty.exp_string("Statuses WEB has): ").unwrap();
    pty.send_line("2").unwrap();
    pty.exp_string("Write app/.config/tm/scheme.toml and app/.tm.toml? [y/N] ")
        .unwrap();
    finish(&mut pty, "y");
    exited(&pty, 0);
    let scheme = std::fs::read_to_string(app.join(".config/tm/scheme.toml")).unwrap();
    assert!(scheme.contains("[projects.WEB.types.epic]"), "{scheme}");
    let file = std::fs::read_to_string(app.join(".tm.toml")).unwrap();
    for view in RepoFile::parse(&file).unwrap().views {
        assert_eq!(view.project.as_deref(), Some("WEB"), "{}", view.name);
    }
}

#[test]
fn a_mapped_repo_keeps_what_it_has_on_enter_or_when_no_preset_fits() {
    let scratch = Scratch::new();
    let (repo, path, workspace) = mapped(&scratch);
    let before = std::fs::read_to_string(&path).unwrap();
    let mut pty = tm_pty(&scratch, &repo, &["init"]);
    pty.exp_string(KEEP).unwrap();
    let rest = finish(&mut pty, "");
    exited(&pty, 0);
    assert!(!rest.contains("Commit"), "{rest}");

    // The end of input is no choice either.
    let mut pty = tm_pty(&scratch, &repo, &["init"]);
    pty.exp_string(KEEP).unwrap();
    pty.send_control('d').unwrap();
    pty.exp_string("Add tm's lines to AGENTS.md?").unwrap();
    pty.send_line("n").unwrap();
    pty.exp_eof().unwrap();
    exited(&pty, 0);

    std::fs::write(workspace.join("scheme.toml"), NO_SPIKE).unwrap();
    let mut pty = tm_pty(&scratch, &repo, &["init"]);
    let asked = pty.exp_string("Add tm's lines to AGENTS.md?").unwrap();
    assert!(!asked.contains("Preset (Enter"), "{asked}");
    pty.send_line("n").unwrap();
    let rest = pty.exp_eof().unwrap();
    exited(&pty, 0);
    for name in ["Minimal", "Jira-style"] {
        assert!(
            rest.contains(&format!("The {name} Preset is left out")),
            "{rest}"
        );
    }
    assert!(!repo.join(".config/tm").exists());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn end_of_input_at_each_question_writes_nothing() {
    for answered in 0..4 {
        let scratch = Scratch::new();
        let repo = fixture(&scratch, "repo");
        let mut tm = tm_pty(&scratch, &repo, &["init"]);
        let questions = [
            (
                "Project key [REP]: ",
                "stopped at the prompt; nothing written",
            ),
            (
                "Project name [repo]: ",
                "stopped at the prompt; nothing written",
            ),
            (PRESET, "stopped at the prompt; nothing written"),
            (
                "Write .config/tm.toml? [y/N] ",
                ".config/tm.toml not written",
            ),
        ];
        for (question, _) in &questions[..answered] {
            tm.exp_string(question).unwrap();
            tm.send_line("").unwrap();
        }
        let (question, refusal) = questions[answered];
        tm.exp_string(question).unwrap();
        tm.send_control('d').unwrap();
        let rest = tm.exp_eof().unwrap();
        assert!(rest.contains(refusal), "at {question:?}: {rest}");
        exited(&tm, 1);
        nothing_written(&scratch, &repo);
    }
}

#[test]
fn a_repo_file_that_appears_while_tm_asks_is_kept() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let mut tm = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    answer_preset(&mut tm, "");
    tm.exp_string("Write .config/tm.toml? [y/N] ").unwrap();
    let theirs = RepoFile {
        workspace: Uuid::now_v7(),
        project: "OTHER".into(),
        paths: Vec::new(),
        claim_expiry: None,
        branch_prefix: BranchPrefix::Auto,
        views: Vec::new(),
    }
    .render();
    std::fs::create_dir_all(repo.join(".config")).unwrap();
    std::fs::write(repo.join(".config/tm.toml"), &theirs).unwrap();
    tm.send_line("y").unwrap();
    tm.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(rest.contains("appeared while waiting"), "{rest}");
    exited(&tm, 1);
    assert_eq!(
        std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap(),
        theirs
    );
    let workspaces = scratch.home().join("workspaces");
    assert_eq!(std::fs::read_dir(&workspaces).map_or(0, Iterator::count), 0);
    assert_eq!(
        std::fs::read_to_string(repo.join("AGENTS.md")).unwrap(),
        "agents\n",
        "the yes to tm's lines is dropped with the refusal"
    );
}

#[test]
fn a_refused_key_is_asked_again_and_the_typed_one_is_written() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let mut tm = tm_pty(&scratch, &repo, &["init"]);

    tm.exp_string("Project key [REP]: ").unwrap();
    tm.send_line("1x").unwrap();
    tm.exp_string("\"1X\" is not a Project key").unwrap();
    tm.exp_string("Project key [REP]: ").unwrap();
    tm.send_line("ops").unwrap();
    tm.exp_string("Project name [repo]: ").unwrap();
    tm.send_line("").unwrap();
    answer_preset(&mut tm, "");
    tm.exp_string("+project = \"OPS\"").unwrap();
    tm.exp_string("Write .config/tm.toml? [y/N] ").unwrap();
    tm.send_line("y").unwrap();
    tm.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    tm.send_line("n").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(rest.contains("Commit .config/tm.toml\r\n"), "{rest}");
    let status = tm.process().wait().unwrap();
    assert!(matches!(status, WaitStatus::Exited(_, 0)), "{status:?}");

    let file =
        RepoFile::parse(&std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap()).unwrap();
    assert_eq!(file.project, "OPS");
    let workspace = Workspace::at(&scratch.home(), file.workspace);
    let store = Store::open_existing(&workspace.store_path(), file.workspace).unwrap();
    let name: String = store
        .connection()
        .query_row("SELECT name FROM projects WHERE key = 'OPS'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(name, "repo", "Enter takes the suggested name");
    let agents = std::fs::read_to_string(repo.join("AGENTS.md")).unwrap();
    assert_eq!(agents, "agents\n", "a no leaves AGENTS.md as it was");
}

#[test]
fn a_fresh_clone_restores_its_workspace_at_the_prompt() {
    const ASKED: &str = "Path to an export of it (Enter to skip): ";
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch, "backup.jsonl");
    let other = Scratch::new();
    let (_, foreign) = exported(&other, "foreign.jsonl");
    let home = scratch.0.join("other-home");

    let mut tm = elsewhere(&scratch, &home, &repo, &["init"]);
    tm.exp_string("which this machine lacks").unwrap();
    tm.exp_string(ASKED).unwrap();
    tm.send_line("-").unwrap();
    tm.exp_string("- is not a file; give the export's path")
        .unwrap();
    tm.exp_string(ASKED).unwrap();
    tm.send_line(foreign.to_str().unwrap()).unwrap();
    tm.exp_string("is an export of Workspace").unwrap();
    tm.exp_string(ASKED).unwrap();
    assert!(
        !home.join("workspaces").exists(),
        "refusals restore nothing"
    );
    tm.send_line(file.to_str().unwrap()).unwrap();
    tm.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    tm.send_line("n").unwrap();
    let rest = tm.exp_eof().unwrap();
    exited(&tm, 0);
    assert!(rest.contains("already maps"), "{rest}");

    let mut command = jace(&scratch, &repo, &["list"]);
    command.env("TM_HOME", &home);
    let listed = command.stdin(std::process::Stdio::null()).output().unwrap();
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("kept"),
        "{listed:?}"
    );
}

#[test]
fn a_restore_that_lacks_the_named_project_still_reports_what_it_restored() {
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch, "backup.jsonl");
    let home = scratch.0.join("other-home");
    let path = repo.join(".config/tm.toml");
    let mut mapped = RepoFile::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    mapped.project = "ZZZ".into();
    std::fs::write(&path, mapped.render()).unwrap();

    let mut tm = elsewhere(&scratch, &home, &repo, &["init"]);
    tm.exp_string("Path to an export of it (Enter to skip): ")
        .unwrap();
    tm.send_line(file.to_str().unwrap()).unwrap();
    let rest = tm.exp_eof().unwrap();
    exited(&tm, 1);
    assert!(rest.contains("names Project ZZZ"), "{rest}");
    assert!(rest.contains("restored 5 operations"), "{rest}");
    assert!(rest.contains("the same next Keys"), "{rest}");
    let restored = Workspace::at(&home, mapped.workspace);
    assert!(
        Store::open_existing(&restored.store_path(), mapped.workspace).is_ok(),
        "the restore is kept"
    );
}

#[test]
fn a_bd_export_chosen_at_the_prompt_is_imported_and_published() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    std::fs::create_dir(repo.join(".beads")).unwrap();
    let beads = format!(
        "{}/../tm-store/tests/fixtures/beads.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );

    let mut tm = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    answer_preset(&mut tm, "");
    tm.exp_string("Path to a bd export to import (Enter to skip): ")
        .unwrap();
    tm.send_line(&beads).unwrap();
    tm.exp_string("Write .config/tm.toml? [y/N] ").unwrap();
    tm.send_line("y").unwrap();
    tm.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    tm.send_line("n").unwrap();
    let rest = tm.exp_eof().unwrap();
    exited(&tm, 0);
    assert!(!rest.contains("To bring beads' Issues"), "{rest}");

    let file =
        RepoFile::parse(&std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap()).unwrap();
    let workspace = Workspace::at(&scratch.home(), file.workspace);
    let held = |store: &Store| -> i64 {
        store
            .connection()
            .query_row("SELECT count(*) FROM issues", [], |row| row.get(0))
            .unwrap()
    };
    let store = Store::open_existing(&workspace.store_path(), file.workspace).unwrap();
    let imported = held(&store);
    assert!(imported > 0, "{rest}");
    let snapshot = Store::open_snapshot(&workspace.snapshot_path(), file.workspace).unwrap();
    assert_eq!(held(&snapshot), imported, "published after the import");
}

/// A repo with `.beads/` whose Scheme puts task in a Workflow of `statuses`,
/// and a bd export holding one task in progress.
fn beads_under_scheme(scratch: &Scratch, statuses: &str) -> (PathBuf, PathBuf) {
    let repo = fixture(scratch, "repo");
    std::fs::create_dir(repo.join(".beads")).unwrap();
    std::fs::create_dir_all(repo.join(".config/tm")).unwrap();
    std::fs::write(
        repo.join(".config/tm/scheme.toml"),
        format!(
            "[projects.TM.workflows.flow]\nstart = \"open\"\nstatuses = [{statuses}]\n\n[projects.TM.types.task]\nworkflow = \"flow\"\n"
        ),
    )
    .unwrap();
    let beads = scratch.0.join("beads.jsonl");
    std::fs::write(
        &beads,
        "{\"id\": \"b-1\", \"title\": \"one\", \"status\": \"in_progress\"}\n",
    )
    .unwrap();
    (repo, beads)
}

#[test]
fn a_bd_export_the_repo_schemes_workflow_cannot_hold_is_asked_for_again() {
    let scratch = Scratch::new();
    let (repo, beads) = beads_under_scheme(
        &scratch,
        r#"{ id = "open", category = "todo" }, { id = "shipped", category = "done" }"#,
    );
    let mut tm = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    tm.exp_string("Path to a bd export to import (Enter to skip): ")
        .unwrap();
    tm.send_line(beads.to_str().unwrap()).unwrap();
    tm.exp_string("in_progress is not a Status of type task")
        .unwrap();
    tm.exp_string("Path to a bd export to import (Enter to skip): ")
        .unwrap();
    assert!(
        !repo.join(".config/tm.toml").exists(),
        "refused before init writes anything"
    );
}

#[test]
fn a_bd_export_imported_at_init_lands_in_the_repo_schemes_statuses() {
    let scratch = Scratch::new();
    let (repo, beads) = beads_under_scheme(
        &scratch,
        r#"{ id = "open", category = "todo" }, { id = "doing", category = "active" }, { id = "shipped", category = "done" }"#,
    );

    let mut tm = tm_pty(&scratch, &repo, &["init", "--key", "TM", "--name", "repo"]);
    tm.exp_string("Path to a bd export to import (Enter to skip): ")
        .unwrap();
    tm.send_line(beads.to_str().unwrap()).unwrap();
    tm.exp_string("Write .config/tm.toml? [y/N] ").unwrap();
    tm.send_line("y").unwrap();
    tm.exp_string("Add tm's lines to AGENTS.md? [y/N] ")
        .unwrap();
    tm.send_line("n").unwrap();
    let rest = tm.exp_eof().unwrap();
    exited(&tm, 0);

    let file =
        RepoFile::parse(&std::fs::read_to_string(repo.join(".config/tm.toml")).unwrap()).unwrap();
    let workspace = Workspace::at(&scratch.home(), file.workspace);
    let store = Store::open_existing(&workspace.store_path(), file.workspace).unwrap();
    let status: String = store
        .connection()
        .query_row("SELECT status FROM issues", [], |row| row.get(0))
        .unwrap();
    assert_eq!(status, "doing", "{rest}");
}

#[test]
fn setup_writes_the_hooks_on_a_yes_and_nothing_on_a_no() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let local = repo.join(".claude/settings.local.json");
    let shared = repo.join(".claude/settings.json");

    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude"]);
    tm.exp_string("Where should tm's hooks go?").unwrap();
    tm.exp_string("Choose 1 or 2 [1]: ").unwrap();
    tm.send_line("").unwrap();
    tm.exp_string("+++ b/.claude/settings.local.json").unwrap();
    tm.exp_string("Write .claude/settings.local.json? [y/N] ")
        .unwrap();
    tm.send_line("n").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains(".claude/settings.local.json not written"),
        "{rest}"
    );
    assert!(!local.exists());

    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude"]);
    tm.exp_string("Choose 1 or 2 [1]: ").unwrap();
    tm.send_line("3").unwrap();
    tm.exp_string("Choose 1 or 2 [1]: ").unwrap();
    tm.send_line("1").unwrap();
    tm.exp_string("Write .claude/settings.local.json? [y/N] ")
        .unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(rest.contains("it is not committed\r\n"), "{rest}");
    assert!(
        std::fs::read_to_string(&local)
            .unwrap()
            .contains("tm prime")
    );

    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude"]);
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains("tm's hooks are already in .claude/settings.local.json")
            && !rest.contains("Where should"),
        "{rest}"
    );

    // With the hooks in a file, setup acts there without asking where.
    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude", "--undo"]);
    tm.exp_string("Delete .claude/settings.local.json? [y/N] ")
        .unwrap();
    tm.send_line("y").unwrap();
    tm.exp_eof().unwrap();
    assert!(!local.exists());

    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude"]);
    tm.exp_string("Choose 1 or 2 [1]: ").unwrap();
    tm.send_line("2").unwrap();
    tm.exp_string("Write .claude/settings.json? [y/N] ")
        .unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(rest.contains("Commit .claude/settings.json\r\n"), "{rest}");
    assert!(shared.exists() && !local.exists());
}

#[test]
fn end_of_input_where_setup_asks_for_a_file_writes_nothing() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude"]);
    tm.exp_string("Choose 1 or 2 [1]: ").unwrap();
    tm.send_control('d').unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains("stopped at the prompt; nothing written"),
        "{rest}"
    );
    exited(&tm, 1);
    assert!(!repo.join(".claude").exists());
}

#[test]
fn an_undo_across_both_files_writes_neither_when_one_changed_while_it_asked() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let made = crate::support::tm(&scratch, &repo, &["setup", "claude", "--shared", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    let shared = repo.join(".claude/settings.json");
    let local = repo.join(".claude/settings.local.json");
    std::fs::copy(&shared, &local).unwrap();

    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude", "--undo"]);
    tm.exp_string("Delete .claude/settings.json and .claude/settings.local.json? [y/N] ")
        .unwrap();
    std::fs::write(&local, "{\"model\": \"edited\"}\n").unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains(".claude/settings.local.json changed while tm asked; nothing written"),
        "{rest}"
    );
    exited(&tm, 1);
    assert!(shared.exists());
}

#[test]
fn an_undo_across_both_files_asks_apart_to_delete_one_and_edit_the_other() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let shared = repo.join(".claude/settings.json");
    let local = repo.join(".claude/settings.local.json");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    let mine = "{\n  \"model\": \"mine\"\n}\n";
    // The files that hold a setting of their own, and what undo asks.
    let asked = [
        (
            [true, false],
            "Remove tm's hooks from .claude/settings.json and delete .claude/settings.local.json?",
        ),
        (
            [false, true],
            "Remove tm's hooks from .claude/settings.local.json and delete .claude/settings.json?",
        ),
        (
            [true, true],
            "Remove tm's hooks from .claude/settings.json and .claude/settings.local.json?",
        ),
    ];
    for (own, question) in asked {
        for (path, own) in [&shared, &local].into_iter().zip(own) {
            let _ = std::fs::remove_file(path);
            if own {
                std::fs::write(path, mine).unwrap();
            }
        }
        // Local first: with hooks in the shared file, setup leaves it alone.
        for args in [&["setup", "claude"][..], &["setup", "claude", "--shared"]] {
            let made = crate::support::tm(&scratch, &repo, &[args, &["--yes"]].concat());
            assert!(made.status.success(), "{made:?}");
        }
        let mut tm = tm_pty(&scratch, &repo, &["setup", "claude", "--undo"]);
        tm.exp_string(&format!("{question} [y/N] ")).unwrap();
        tm.send_line("y").unwrap();
        tm.exp_eof().unwrap();
        for (path, own) in [&shared, &local].into_iter().zip(own) {
            let left = std::fs::read_to_string(path).ok();
            assert_eq!(left.as_deref(), own.then_some(mine), "{question}");
        }
    }

    // Both hold only settings of their own now; one file alone asks alike.
    let made = crate::support::tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude", "--undo"]);
    tm.exp_string("Remove tm's hooks from .claude/settings.local.json? [y/N] ")
        .unwrap();
    tm.send_line("y").unwrap();
    tm.exp_eof().unwrap();
    assert_eq!(std::fs::read_to_string(&local).unwrap(), mine);
}

#[test]
fn setup_writes_nothing_when_the_file_changed_while_it_asked() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let settings = repo.join(".claude/settings.json");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(&settings, "{}\n").unwrap();

    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude", "--shared"]);
    tm.exp_string("Write .claude/settings.json? [y/N] ")
        .unwrap();
    std::fs::write(&settings, "{\"model\": \"edited\"}\n").unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains(".claude/settings.json changed while tm asked; nothing written"),
        "{rest}"
    );
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        "{\"model\": \"edited\"}\n"
    );

    // A link to the same text, swapped in while tm asked, is still a link.
    let shared = scratch.0.join("shared.json");
    std::fs::write(&shared, "{}\n").unwrap();
    std::fs::write(&settings, "{}\n").unwrap();
    let mut tm = tm_pty(&scratch, &repo, &["setup", "claude", "--shared"]);
    tm.exp_string("Write .claude/settings.json? [y/N] ")
        .unwrap();
    std::fs::remove_file(&settings).unwrap();
    std::os::unix::fs::symlink(&shared, &settings).unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains("is a symlink, so tm leaves it alone"),
        "{rest}"
    );
    let link = std::fs::symlink_metadata(&settings).unwrap();
    assert!(link.file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "{}\n");

    // So is the folder, which would lead the write out of the repo.
    let outside = scratch.0.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let mut tm = tm_pty(&scratch, &repo, &["setup", "codex"]);
    tm.exp_string("Write .codex/hooks.json? [y/N] ").unwrap();
    std::os::unix::fs::symlink(&outside, repo.join(".codex")).unwrap();
    tm.send_line("y").unwrap();
    let rest = tm.exp_eof().unwrap();
    assert!(rest.contains("is in a symlinked folder"), "{rest}");
    assert!(!outside.join("hooks.json").exists());

    let mut tm = tm_pty(&scratch, &repo, &["setup", "codex"]);
    let rest = tm.exp_eof().unwrap();
    assert!(
        rest.contains("is in a symlinked folder") && !rest.contains("[y/N]"),
        "refused before it asks: {rest}"
    );
}
