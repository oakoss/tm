use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

use crate::support::{Scratch, fixture, git, jace, text, tm, tm_command};

const SETTINGS: &str = ".claude/settings.json";
const LOCAL: &str = ".claude/settings.local.json";

fn doc(stdout: &[u8]) -> Value {
    serde_json::from_slice(stdout).unwrap()
}

fn agent_command(scratch: &Scratch, repo: &Path, args: &[&str]) -> Command {
    let mut command = tm_command();
    command
        .args(args)
        .current_dir(repo)
        .env("TM_HOME", scratch.home())
        .env("TM_AGENT", "claude")
        .env("TM_ACTOR", "jace");
    command
}

fn as_agent(scratch: &Scratch, repo: &Path, args: &[&str]) -> Output {
    agent_command(scratch, repo, args).output().unwrap()
}

#[test]
fn each_hook_exits_quietly_where_tm_is_not_installed() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let made = tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    let written = doc(&fs::read(repo.join(LOCAL)).unwrap());
    let commands: Vec<&str> = written["hooks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|groups| groups.as_array().unwrap())
        .flat_map(|group| group["hooks"].as_array().unwrap())
        .map(|handler| handler["command"].as_str().unwrap())
        .collect();
    assert_eq!(commands.len(), 6);
    for command in commands {
        let ran = Command::new("/bin/sh")
            .args(["-c", command])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{command}: {ran:?}");
        assert!(
            ran.stdout.is_empty() && ran.stderr.is_empty(),
            "{command}: {ran:?}"
        );
    }
}

#[test]
fn yes_writes_the_hooks_once_and_undo_removes_the_file_it_made() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");

    // Git's default excludes file, where Claude Code ignores the local file.
    let made = jace(&scratch, &repo, &["setup", "claude", "--yes"])
        .env("XDG_CONFIG_HOME", &scratch.0)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let shown = text(&made.stdout);
    assert!(
        shown.starts_with("--- /dev/null\n+++ b/.claude/settings.local.json\n"),
        "{shown}"
    );
    assert!(
        shown.ends_with(".claude/settings.local.json stays on this machine; it is not committed\n"),
        "{shown}"
    );
    assert!(
        text(&made.stderr).contains(
            "git does not ignore .claude/settings.local.json, so it could be committed; add it \
             to .gitignore"
        ),
        "{made:?}"
    );
    assert!(!repo.join(SETTINGS).exists());
    assert!(
        shown.contains(
            "Added tm's hooks to .claude/settings.local.json: tm prime when a session starts, \
             each sub-agent's tm commands written under its own name, a warning before an edit to \
             a file another session's Claim covers, a heartbeat after each tool use, and \
             releasing Claims when a sub-agent or the session ends."
        ),
        "the summary names every hook it writes: {shown}"
    );
    let written: Value =
        serde_json::from_str(&fs::read_to_string(repo.join(LOCAL)).unwrap()).unwrap();
    let events = [
        "SessionStart",
        "PreToolUse",
        "PostToolUse",
        "SubagentStop",
        "SessionEnd",
    ];
    let commands: Vec<&str> = events
        .iter()
        .map(|event| {
            written["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
        })
        .collect();
    let guard = "command -v tm >/dev/null || exit 0; ";
    assert_eq!(
        commands,
        [
            "tm prime",
            "tm hook pre-bash claude || exit 1",
            "cd \"${CLAUDE_PROJECT_DIR:?}\" && tm hook heartbeat claude",
            "cd \"${CLAUDE_PROJECT_DIR:?}\" && tm hook subagent-stop claude || exit 1",
            "cd \"${CLAUDE_PROJECT_DIR:?}\" && tm hook session-end claude",
        ]
        .map(|command| format!("{guard}{command}"))
    );
    assert_eq!(written["hooks"]["PreToolUse"][0]["matcher"], "Bash");
    assert_eq!(written["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 10);
    let edit = &written["hooks"]["PreToolUse"][1];
    assert_eq!(edit["matcher"], "Edit|MultiEdit|Write|NotebookEdit");
    assert_eq!(
        edit["hooks"][0]["command"],
        format!("{guard}cd \"${{CLAUDE_PROJECT_DIR:?}}\" && tm hook pre-edit claude || exit 1")
    );
    assert_eq!(written["hooks"]["PostToolUse"][0]["matcher"], "*");
    assert_eq!(
        written["hooks"]["PostToolUse"][0]["hooks"][0]["async"],
        true
    );
    assert_eq!(
        written["hooks"]["SubagentStop"][0]["hooks"][0]["timeout"],
        10
    );
    assert_eq!(written["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"], 10);

    let again = tm(&scratch, &repo, &["--json", "setup", "claude", "--yes"]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(doc(&again.stdout)["data"]["changed"], serde_json::json!([]));

    let undone = tm(
        &scratch,
        &repo,
        &["--json", "setup", "claude", "--undo", "--yes"],
    );
    assert!(undone.status.success(), "{undone:?}");
    let data = &doc(&undone.stdout)["data"];
    assert_eq!(data["deleted"], true);
    assert_eq!(data["changed"].as_array().unwrap().len(), 6);
    assert_eq!(data["commit"], serde_json::json!([]));
    assert!(!repo.join(LOCAL).exists());

    let none = tm(&scratch, &repo, &["setup", "claude", "--undo", "--yes"]);
    assert!(none.status.success(), "{none:?}");
    assert_eq!(
        text(&none.stdout),
        ".claude/settings.local.json holds none of tm's hooks; nothing to remove\n"
    );
}

#[test]
fn shared_writes_the_file_everyone_runs_and_a_rerun_keeps_hooks_where_they_are() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");

    let made = tm(&scratch, &repo, &["setup", "claude", "--shared", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    assert!(
        text(&made.stdout).ends_with("Commit .claude/settings.json\n"),
        "{made:?}"
    );
    assert!(!text(&made.stderr).contains("gitignore"), "{made:?}");
    assert!(repo.join(SETTINGS).exists() && !repo.join(LOCAL).exists());

    let again = tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert_eq!(
        text(&again.stdout),
        "tm's hooks are already in .claude/settings.json\n",
        "{again:?}"
    );
    assert!(!repo.join(LOCAL).exists());

    // Hooks in both files run once in Claude Code; one undo takes both out.
    fs::copy(repo.join(SETTINGS), repo.join(LOCAL)).unwrap();
    let both = tm(&scratch, &repo, &["setup", "claude", "--shared", "--yes"]);
    assert!(
        text(&both.stderr).contains(".claude/settings.local.json holds tm's hooks too"),
        "{both:?}"
    );
    let undone = tm(
        &scratch,
        &repo,
        &["--json", "setup", "claude", "--undo", "--yes"],
    );
    assert!(undone.status.success(), "{undone:?}");
    let data = &doc(&undone.stdout)["data"];
    assert_eq!(
        (&data["file"], &data["also"]["file"]),
        (&serde_json::json!(SETTINGS), &serde_json::json!(LOCAL))
    );
    assert!(!repo.join(SETTINGS).exists() && !repo.join(LOCAL).exists());
}

#[test]
fn the_diff_shown_is_what_a_yes_writes_and_leaves_out_what_stays() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let far: Vec<String> = (0..12)
        .map(|n| format!("      \"Bash(mine {n}:*)\",\n"))
        .collect();
    let far = far.concat();
    let owners = format!(
        "{{\n  \"hooks\": {{\n    \"SessionStart\": [\n      {{\n        \"hooks\": [\n          {{\n            \
         \"type\": \"command\",\n            \"command\": \"echo mine\u{202e}\"\n          }}\n        ]\n      }}\n    \
         ]\n  }},\n  \"permissions\": {{\n    \"allow\": [\n{far}      \"Bash(ls:*)\"\n    ]\n  }}\n}}\n"
    );
    fs::create_dir_all(repo.join(".claude")).unwrap();
    fs::write(repo.join(LOCAL), &owners).unwrap();
    let asked = tm(&scratch, &repo, &["--json", "setup", "claude"]);
    let diff = doc(&asked.stdout)["diff"].as_str().unwrap().to_owned();
    assert_eq!(fs::read_to_string(repo.join(LOCAL)).unwrap(), owners);
    assert!(!diff.contains("mine 6"), "far from every change: {diff}");

    fs::write(repo.join("shown.patch"), &diff).unwrap();
    git(&scratch, &repo, &["apply", "shown.patch"]);
    let shown = fs::read_to_string(repo.join(LOCAL)).unwrap();
    fs::write(repo.join(LOCAL), &owners).unwrap();
    let yes = tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert!(yes.status.success(), "{yes:?}");
    assert_eq!(fs::read_to_string(repo.join(LOCAL)).unwrap(), shown);
    let read = text(&yes.stdout);
    assert!(read.contains(r"echo mine\u{202e}"), "{read}");
    assert!(!read.contains('\u{202e}'), "nothing unseen: {read:?}");

    let asked = tm(&scratch, &repo, &["--json", "setup", "claude", "--undo"]);
    let diff = doc(&asked.stdout)["diff"].as_str().unwrap().to_owned();
    fs::write(repo.join("shown.patch"), &diff).unwrap();
    git(&scratch, &repo, &["apply", "shown.patch"]);
    assert_eq!(fs::read_to_string(repo.join(LOCAL)).unwrap(), owners);
}

#[test]
fn undo_across_both_files_shows_both_and_writes_neither_unless_both_can_be() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let made = tm(&scratch, &repo, &["setup", "claude", "--shared", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    fs::copy(repo.join(SETTINGS), repo.join(LOCAL)).unwrap();

    let asked = tm(&scratch, &repo, &["--json", "setup", "claude", "--undo"]);
    assert!(!asked.status.success(), "{asked:?}");
    let refusal = doc(&asked.stdout);
    let diff = refusal["diff"].as_str().unwrap();
    assert!(
        diff.contains("--- a/.claude/settings.json")
            && diff.contains("--- a/.claude/settings.local.json"),
        "{refusal}"
    );
    assert!(
        refusal["message"]
            .as_str()
            .unwrap()
            .starts_with(".claude/settings.json and .claude/settings.local.json not written"),
        "{refusal}"
    );
    let whole = fs::read(repo.join(LOCAL)).unwrap();
    fs::write(repo.join("shown.patch"), diff).unwrap();
    git(&scratch, &repo, &["apply", "shown.patch"]);
    assert!(
        !repo.join(SETTINGS).exists() && !repo.join(LOCAL).exists(),
        "the diff deletes what a yes does: {diff}"
    );
    fs::create_dir_all(repo.join(".claude")).unwrap();
    for file in [SETTINGS, LOCAL] {
        fs::write(repo.join(file), &whole).unwrap();
    }

    let mut perms = fs::metadata(repo.join(LOCAL)).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(repo.join(LOCAL), perms).unwrap();
    let refused = tm(&scratch, &repo, &["setup", "claude", "--undo", "--yes"]);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        repo.join(SETTINGS).exists() && repo.join(LOCAL).exists(),
        "{refused:?}"
    );
    let said = text(&refused.stderr);
    let again = ".claude/settings.json holds tm's hooks too; run tm setup claude --undo again";
    assert!(said.contains(again), "the writable one: {said}");

    // Both refused are named at once, the hooks each holds listed once, and
    // one an older tm wrote in either listed too.
    let outside = scratch.0.join("outside");
    fs::rename(repo.join(".claude"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, repo.join(".claude")).unwrap();
    let held = String::from_utf8(whole).unwrap();
    let aged = held.replace("command -v tm >/dev/null || exit 0; tm prime", "tm prime");
    assert_ne!(aged, held);
    fs::write(outside.join("settings.json"), aged).unwrap();
    let out = tm(&scratch, &repo, &["--json", "setup", "claude", "--undo"]);
    let refusal = doc(&out.stdout);
    let message = refusal["message"].as_str().unwrap();
    for file in [SETTINGS, LOCAL] {
        let linked = format!("{file} is in a symlinked folder");
        assert!(message.contains(&linked), "{refusal}");
    }
    let remove = refusal["remove"].as_array().unwrap();
    assert_eq!(remove.len(), 7, "six of today's and the older: {refusal}");
    assert!(remove.contains(&"tm prime".into()), "{refusal}");
    assert_eq!(refusal["warnings"], serde_json::json!([]));
}

#[test]
fn a_settings_file_in_a_linked_folder_is_left_alone_and_its_real_path_named() {
    let scratch = Scratch::new();
    for (harness, folder, file) in [
        ("claude", ".claude", "settings.local.json"),
        ("codex", ".codex", "hooks.json"),
    ] {
        let repo = fixture(&scratch, harness);
        let outside = scratch.0.join(format!("{harness}-outside"));
        let refused = |args: &[&str]| {
            let out = tm(
                &scratch,
                &repo,
                &[&["--json", "setup", harness], args].concat(),
            );
            let refusal = doc(&out.stdout);
            assert_eq!(refusal["error"], "setup_refused", "{refusal}");
            if !args.contains(&"--undo") {
                assert!(refusal["add"]["hooks"]["SessionStart"].is_array());
                assert_eq!(refusal["remove"], serde_json::json!([]));
            }
            refusal["message"].as_str().unwrap().to_owned()
        };
        std::os::unix::fs::symlink(&outside, repo.join(folder)).unwrap();
        let said = refused(&["--yes"]);
        let linked = format!("{folder}/{file} is in a symlinked folder, so tm leaves it alone; ");
        let gone = format!("{linked}the link cannot be followed (No such file");
        assert!(said.starts_with(&gone), "{said}");
        assert!(!outside.exists());

        fs::create_dir(&outside).unwrap();
        let real = fs::canonicalize(&outside).unwrap().join(file);
        let named = format!("{linked}change {} instead", real.display());
        assert_eq!(refused(&["--yes"]), named);
        assert!(!real.exists(), "{harness}");

        // A link within the linked folder is followed to its end, and what
        // is there, which may be no settings file, is not shown.
        let further = scratch.0.join(format!("{harness}-\u{1b}further.json"));
        fs::write(&further, "{\"token\": \"secret\"}\n").unwrap();
        std::os::unix::fs::symlink(&further, &real).unwrap();
        let end = fs::canonicalize(&outside).unwrap();
        let end = end.with_file_name(format!("{harness}-\\u{{1b}}further.json"));
        let named_end = format!("{linked}change {} instead", end.display());
        assert_eq!(refused(&["--yes"]), named_end);
        for args in [&["--yes"][..], &["--yes", "--json"]] {
            let out = tm(&scratch, &repo, &[&["setup", harness], args].concat());
            let shown = text(&out.stdout);
            assert!(shown.contains("tm hook"), "{out:?}");
            assert!(!shown.contains("secret"), "{out:?}");
        }
        fs::remove_file(&further).unwrap();
        let said = refused(&["--yes"]);
        assert!(said.starts_with(&gone), "{said}");
        fs::remove_file(&real).unwrap();

        // Hooks an older tm wrote there stay too.
        fs::remove_file(repo.join(folder)).unwrap();
        let made = tm(&scratch, &repo, &["setup", harness, "--yes"]);
        assert!(made.status.success(), "{made:?}");
        fs::rename(repo.join(folder).join(file), &real).unwrap();
        fs::remove_dir(repo.join(folder)).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(folder)).unwrap();
        let held = fs::read(&real).unwrap();
        assert_eq!(refused(&["--undo", "--yes"]), named);
        assert_eq!(fs::read(&real).unwrap(), held, "{harness}");
    }
}

#[test]
fn changing_a_linked_file_by_hand_as_tm_lists_is_what_setup_would_do() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let outside = scratch.0.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, repo.join(".claude")).unwrap();
    let real = outside.join("settings.local.json");
    let mine = serde_json::json!({
        "model": "mine",
        "hooks": { "SessionStart": [{ "hooks": [{ "type": "command", "command": "echo mine" }] }] },
    });
    // `tm prime` unguarded is a hook an older tm wrote.
    let mut settings = mine.clone();
    let older = serde_json::json!({ "hooks": [{ "type": "command", "command": "tm prime" }] });
    let start = &mut settings["hooks"]["SessionStart"];
    start.as_array_mut().unwrap().push(older);
    let listed = |undo: &[&str]| {
        let args = [&["setup", "claude"], undo].concat();
        let out = tm(&scratch, &repo, &[&["--json"], &args[..]].concat());
        let refusal = doc(&out.stdout);
        let shown = tm(&scratch, &repo, &args);
        (refusal, text(&shown.stdout))
    };
    let take_out = |settings: &mut Value, commands: &Value| {
        let commands = commands.as_array().unwrap();
        for (_, groups) in settings["hooks"].as_object_mut().unwrap() {
            let ours = |group: &Value| commands.contains(&group["hooks"][0]["command"]);
            groups.as_array_mut().unwrap().retain(|group| !ours(group));
        }
    };

    fs::write(&real, settings.to_string()).unwrap();
    let (refusal, shown) = listed(&[]);
    assert_eq!(refusal["remove"], serde_json::json!(["tm prime"]));
    assert!(shown.starts_with("Add these hooks by hand:\n{"), "{shown}");
    let out = "Take out each hook with one of these commands:\n  tm prime\n";
    assert!(shown.ends_with(out), "{shown}");
    take_out(&mut settings, &refusal["remove"]);
    for (event, groups) in refusal["add"]["hooks"].as_object().unwrap() {
        let held = &mut settings["hooks"][event];
        if held.is_null() {
            *held = serde_json::json!([]);
        }
        let groups = groups.as_array().unwrap().clone();
        held.as_array_mut().unwrap().extend(groups);
    }
    fs::write(&real, settings.to_string()).unwrap();
    let done = tm(&scratch, &repo, &["setup", "claude"]);
    let already = "tm's hooks are already in .claude/settings.local.json\n";
    assert_eq!(text(&done.stdout), already, "{done:?}");

    // One of today's hooks put back as an older tm wrote it.
    let whole = settings.to_string();
    let aged = whole.replace("command -v tm >/dev/null || exit 0; tm prime", "tm prime");
    assert_ne!(aged, whole);
    settings = serde_json::from_str(&aged).unwrap();
    fs::write(&real, aged).unwrap();
    let (refusal, _) = listed(&[]);
    let add: Vec<&String> = refusal["add"]["hooks"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(add, ["SessionStart"], "the rest are in already");
    let (refusal, shown) = listed(&["--undo"]);
    assert_eq!(refusal["remove"].as_array().unwrap().len(), 6);
    assert!(shown.starts_with("Take out each hook"), "{shown}");
    assert!(shown.contains("\n  tm prime\n"), "{shown}");
    take_out(&mut settings, &refusal["remove"]);
    fs::write(&real, settings.to_string()).unwrap();
    let done = tm(&scratch, &repo, &["setup", "claude", "--undo"]);
    let none = ".claude/settings.local.json holds none of tm's hooks; nothing to remove\n";
    assert_eq!(text(&done.stdout), none, "{done:?}");
    assert_eq!(
        settings["hooks"]["SessionStart"],
        mine["hooks"]["SessionStart"]
    );

    fs::write(&real, r#"{"secret": 1, "secret": 2}"#).unwrap();
    let out = tm(&scratch, &repo, &["setup", "claude"]);
    let said = text(&out.stderr);
    assert!(said.contains("duplicate key at line 1"), "{said}");
    assert!(!said.contains("secret"), "{said}");
}

#[test]
fn git_s_own_complaints_stay_out_of_the_json_stream() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let exclude = repo.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, "").unwrap();
    fs::set_permissions(&exclude, fs::Permissions::from_mode(0o000)).unwrap();
    let out = tm(&scratch, &repo, &["--json", "setup", "claude", "--yes"]);
    fs::set_permissions(&exclude, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out.stderr), "", "{out:?}");
    doc(&out.stdout);
}

#[test]
fn hooks_in_the_local_file_are_found_there() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let made = tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    let again = tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert_eq!(
        text(&again.stdout),
        "tm's hooks are already in .claude/settings.local.json\n",
        "{again:?}"
    );

    let both = tm(&scratch, &repo, &["setup", "claude", "--shared", "--yes"]);
    assert!(
        text(&both.stderr).contains(".claude/settings.local.json holds tm's hooks too"),
        "{both:?}"
    );
    fs::remove_file(repo.join(SETTINGS)).unwrap();

    let undone = tm(
        &scratch,
        &repo,
        &["setup", "claude", "--undo", "--shared", "--yes"],
    );
    assert!(undone.status.success(), "{undone:?}");
    assert!(
        text(&undone.stdout)
            .ends_with("}\nDeleted .claude/settings.local.json, which held only tm's hooks\n"),
        "{undone:?}"
    );
    assert!(!repo.join(LOCAL).exists() && !repo.join(SETTINGS).exists());
}

#[test]
fn where_git_cannot_say_whether_it_ignores_the_local_file_setup_says_so() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let no_git = scratch.0.join("no-git");
    fs::create_dir_all(&no_git).unwrap();
    let out = jace(&scratch, &repo, &["--json", "setup", "claude", "--yes"])
        .env("PATH", &no_git)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        doc(&out.stdout)["warnings"],
        serde_json::json!([
            "cannot tell whether git ignores .claude/settings.local.json; check it stays out of commits"
        ])
    );
}

#[test]
fn a_settings_file_tm_cannot_read_is_named_not_passed_over() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    fs::create_dir_all(repo.join(".claude")).unwrap();
    fs::write(repo.join(SETTINGS), "{ not json").unwrap();
    for args in [
        &["--json", "setup", "claude", "--yes"][..],
        &["--json", "setup", "claude", "--undo", "--yes"],
    ] {
        let out = tm(&scratch, &repo, args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let refusal = doc(&out.stdout);
        assert_eq!(refusal["error"], "setup_refused", "{args:?}");
        assert!(
            refusal["message"]
                .as_str()
                .unwrap()
                .starts_with(".claude/settings.json is not valid JSON"),
            "{refusal}"
        );
    }
    assert!(!repo.join(LOCAL).exists());

    fs::remove_file(repo.join(SETTINGS)).unwrap();
    fs::write(repo.join(LOCAL), "{}").unwrap();
    fs::set_permissions(repo.join(LOCAL), fs::Permissions::from_mode(0o000)).unwrap();
    let out = tm(&scratch, &repo, &["--json", "setup", "claude", "--yes"]);
    fs::set_permissions(repo.join(LOCAL), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!out.status.success(), "{out:?}");
    let refusal = doc(&out.stdout);
    let message = refusal["message"].as_str().unwrap();
    assert!(
        message.starts_with("cannot read .claude/settings.local.json (")
            && message.ends_with("; fix it, then run tm setup again"),
        "{refusal}"
    );
}

#[test]
fn a_local_file_git_ignores_is_not_warned_about() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    fs::write(repo.join(".gitignore"), ".claude/settings.local.json\n").unwrap();
    let made = jace(&scratch, &repo, &["setup", "claude", "--yes"])
        .env("XDG_CONFIG_HOME", &scratch.0)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    assert!(!text(&made.stderr).contains("gitignore"), "{made:?}");
}

#[test]
fn codex_setup_says_its_file_is_shared_unless_git_ignores_it() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let setup = |more: &[&str]| {
        let args = [&["setup", "codex", "--yes"], more].concat();
        let out = tm(&scratch, &repo, &args);
        assert!(out.status.success(), "{out:?}");
        text(&out.stdout)
    };
    let said = setup(&[]);
    assert!(
        said.ends_with(
            "Commit .codex/hooks.json to give everyone who clones the repo these hooks, or add \
             it to .gitignore to keep them yours\n"
        ),
        "{said}"
    );
    let undone = setup(&["--undo"]);
    assert!(!undone.contains("Commit"), "git never had it: {undone}");

    fs::write(repo.join(".gitignore"), ".codex/\n").unwrap();
    let said = setup(&[]);
    assert!(
        said.ends_with(".codex/hooks.json stays on this machine; it is not committed\n"),
        "{said}"
    );
    let undone = setup(&["--undo"]);
    assert!(!undone.contains("Commit"), "{undone}");

    // Tracked, the file is committed whatever .gitignore says.
    fs::create_dir_all(repo.join(".codex")).unwrap();
    fs::write(repo.join(".codex/hooks.json"), "{}\n").unwrap();
    git(&scratch, &repo, &["add", "--force", ".codex/hooks.json"]);
    assert!(setup(&[]).ends_with("Commit .codex/hooks.json\n"));
    fs::write(repo.join(".gitignore"), "").unwrap();
    let undone = setup(&["--undo"]);
    let gone = "Deleted .codex/hooks.json, which held only tm's hooks\nCommit .codex/hooks.json\n";
    assert!(undone.ends_with(gone), "{undone}");
}

#[test]
fn codex_has_one_hooks_file_so_shared_is_refused() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    let out = tm(
        &scratch,
        &repo,
        &["--json", "setup", "codex", "--shared", "--yes"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(doc(&out.stdout)["error"], "usage");
    assert!(!repo.join(".codex").exists());
}

#[test]
fn the_owners_settings_survive_setup_and_undo_byte_for_byte() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    fs::create_dir_all(repo.join(".claude")).unwrap();
    let owners = r#"{
  "permissions": {
    "allow": [
      "Bash(cargo test:*)"
    ]
  },
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "Edit",
        "hooks": [
          {
            "type": "command",
            "command": "cargo fmt"
          }
        ]
      }
    ]
  },
  "env": {
    "A": "1"
  }
}
"#;
    fs::write(repo.join(SETTINGS), owners).unwrap();

    let made = tm(&scratch, &repo, &["setup", "claude", "--shared", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    let merged = fs::read_to_string(repo.join(SETTINGS)).unwrap();
    assert!(
        merged
            .starts_with("{\n  \"permissions\": {\n    \"allow\": [\n      \"Bash(cargo test:*)\""),
        "{merged}"
    );
    assert!(
        merged.ends_with("  \"env\": {\n    \"A\": \"1\"\n  }\n}\n"),
        "{merged}"
    );
    let shown = text(&made.stdout);
    assert!(
        !shown.contains("-  \"permissions\""),
        "only tm's lines change: {shown}"
    );

    let undone = tm(&scratch, &repo, &["setup", "claude", "--undo", "--yes"]);
    assert!(undone.status.success(), "{undone:?}");
    assert_eq!(fs::read_to_string(repo.join(SETTINGS)).unwrap(), owners);
    let taken_out = "Removed tm's hooks from .claude/settings.json\n";
    assert!(text(&undone.stdout).ends_with(taken_out), "{undone:?}");

    git(&scratch, &repo, &["add", SETTINGS]);
    for args in [&["--shared"], &["--undo"]] {
        let args = [&["setup", "claude", "--yes"], &args[..]].concat();
        let out = tm(&scratch, &repo, &args);
        let commit = "Commit .claude/settings.json\n";
        assert!(text(&out.stdout).ends_with(commit), "tracked: {out:?}");
    }

    for variant in [owners.trim_end().to_owned(), owners.replace('\n', "\r\n")] {
        fs::write(repo.join(SETTINGS), &variant).unwrap();
        for args in [
            &["setup", "claude", "--shared", "--yes"][..],
            &["setup", "claude", "--undo", "--yes"],
        ] {
            let out = tm(&scratch, &repo, args);
            assert!(out.status.success(), "{args:?}: {out:?}");
        }
        assert_eq!(fs::read_to_string(repo.join(SETTINGS)).unwrap(), variant);
    }
}

#[test]
fn nothing_is_written_without_a_yes() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");

    let json = tm(&scratch, &repo, &["--json", "setup", "claude"]);
    assert!(!json.status.success(), "{json:?}");
    let refusal = doc(&json.stdout);
    assert_eq!(refusal["error"], "setup_refused");
    assert!(
        refusal["diff"]
            .as_str()
            .unwrap()
            .contains("+            \"command\": \"command -v tm >/dev/null || exit 0; tm prime\""),
        "{refusal}"
    );

    // A stdout that takes no writes cannot show the diff a --yes confirms.
    let unwritable = scratch.0.join("read-only-stdout");
    fs::write(&unwritable, "").unwrap();
    let blind = tm_command()
        .args(["setup", "claude", "--yes"])
        .current_dir(&repo)
        .env("TM_HOME", scratch.home())
        .env("TM_ACTOR", "jace")
        .stdout(fs::File::open(&unwritable).unwrap())
        .output()
        .unwrap();
    assert!(!blind.status.success(), "{blind:?}");
    assert!(
        text(&blind.stderr).contains("cannot write output"),
        "{blind:?}"
    );
    assert!(!repo.join(".claude").exists());
}

#[test]
fn an_agent_is_only_shown_the_diff_even_with_yes() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");

    let agent = as_agent(&scratch, &repo, &["setup", "claude"]);
    assert!(!agent.status.success(), "{agent:?}");
    assert!(
        text(&agent.stdout).starts_with("--- /dev/null\n"),
        "the diff is shown"
    );
    assert!(
        text(&agent.stderr).contains(
            "a person runs tm setup claude from their own terminal to write it, since a \
             command run in the Agent's session, Claude Code's ! included, counts as the Agent"
        ),
        "{agent:?}"
    );
    assert!(!repo.join(".claude").exists());

    // An Agent's --yes is not a person's, in JSON or not.
    let yes = as_agent(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert!(!yes.status.success(), "{yes:?}");
    assert!(text(&yes.stdout).starts_with("--- /dev/null\n"), "{yes:?}");
    let json = as_agent(&scratch, &repo, &["--json", "setup", "claude", "--yes"]);
    assert!(!json.status.success(), "{json:?}");
    let refusal = doc(&json.stdout);
    assert_eq!(refusal["error"], "setup_refused");
    assert!(
        refusal["diff"]
            .as_str()
            .unwrap()
            .contains("+            \"command\": \"command -v tm >/dev/null || exit 0; tm prime\""),
        "{refusal}"
    );
    let harness = agent_command(&scratch, &repo, &["setup", "claude", "--yes"])
        .env_remove("TM_AGENT")
        .env("CLAUDE_CODE_SESSION_ID", "s1")
        .output()
        .unwrap();
    assert!(!harness.status.success(), "{harness:?}");
    assert!(!repo.join(".claude").exists());

    // An Agent is refused even when the diff cannot be shown to it.
    let unwritable = scratch.0.join("read-only-stdout");
    fs::write(&unwritable, "").unwrap();
    let unshown = agent_command(&scratch, &repo, &["setup", "claude", "--yes"])
        .stdout(fs::File::open(&unwritable).unwrap())
        .output()
        .unwrap();
    assert!(!unshown.status.success(), "{unshown:?}");
    let stderr = text(&unshown.stderr);
    assert!(
        stderr.contains("a person runs tm setup claude from their own terminal to write it")
            && stderr.contains("the diff was not shown: cannot write output"),
        "{unshown:?}"
    );
    assert!(!repo.join(".claude").exists());

    // Nor can an Agent take them out.
    let made = tm(&scratch, &repo, &["setup", "claude", "--yes"]);
    assert!(made.status.success(), "{made:?}");
    let undo = as_agent(&scratch, &repo, &["setup", "claude", "--undo", "--yes"]);
    assert!(!undo.status.success(), "{undo:?}");
    assert!(
        text(&undo.stdout).starts_with("--- a/.claude/settings.local.json\n"),
        "{undo:?}"
    );
    assert!(
        text(&undo.stderr)
            .contains("a person runs tm setup claude --undo from their own terminal to write it"),
        "{undo:?}"
    );
    let json = as_agent(
        &scratch,
        &repo,
        &["--json", "setup", "claude", "--undo", "--yes"],
    );
    assert!(!json.status.success(), "{json:?}");
    let refusal = doc(&json.stdout);
    assert_eq!(refusal["error"], "setup_refused");
    assert!(
        refusal["message"]
            .as_str()
            .unwrap()
            .contains("a person runs tm setup claude --undo from their own terminal to write it"),
        "{refusal}"
    );
    assert!(repo.join(LOCAL).exists());
}

#[test]
fn a_file_tm_cannot_merge_into_is_left_alone() {
    let scratch = Scratch::new();
    let repo = fixture(&scratch, "repo");
    fs::create_dir_all(repo.join(".claude")).unwrap();
    for broken in [
        "{ not json",
        "[]",
        "{\"hooks\": []}",
        "{\"hooks\": {}, \"hooks\": {\"Stop\": []}}",
    ] {
        fs::write(repo.join(SETTINGS), broken).unwrap();
        let out = tm(
            &scratch,
            &repo,
            &["--json", "setup", "claude", "--shared", "--yes"],
        );
        assert!(!out.status.success(), "{broken}: {out:?}");
        assert_eq!(doc(&out.stdout)["error"], "setup_refused", "{broken}");
        assert_eq!(fs::read_to_string(repo.join(SETTINGS)).unwrap(), broken);
    }

    fs::write(repo.join(SETTINGS), "{}\n").unwrap();
    fs::set_permissions(repo.join(SETTINGS), fs::Permissions::from_mode(0o444)).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["--json", "setup", "claude", "--shared", "--yes"],
    );
    assert_eq!(doc(&out.stdout)["error"], "setup_refused", "{out:?}");
    assert_eq!(fs::read_to_string(repo.join(SETTINGS)).unwrap(), "{}\n");
    fs::remove_file(repo.join(SETTINGS)).unwrap();

    // The rename that writes the file would replace a link with a copy, and
    // undo would delete the link.
    let elsewhere = scratch.0.join("shared-settings.json");
    for (text, args) in [
        (
            "{}\n",
            &["--json", "setup", "claude", "--shared", "--yes"][..],
        ),
        (
            "{\"hooks\": {\"SessionStart\": [{\"hooks\": [{\"command\": \"tm prime\"}]}]}}\n",
            &["--json", "setup", "claude", "--undo", "--yes"],
        ),
    ] {
        fs::write(&elsewhere, text).unwrap();
        std::os::unix::fs::symlink(&elsewhere, repo.join(SETTINGS)).unwrap();
        let out = tm(&scratch, &repo, args);
        assert_eq!(
            doc(&out.stdout)["error"],
            "setup_refused",
            "{args:?}: {out:?}"
        );
        let link = fs::symlink_metadata(repo.join(SETTINGS)).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), text);
        fs::remove_file(repo.join(SETTINGS)).unwrap();
    }

    let outside = scratch.0.join("plain");
    fs::create_dir_all(&outside).unwrap();
    let out = tm(&scratch, &outside, &["--json", "setup", "claude", "--yes"]);
    assert_eq!(doc(&out.stdout)["error"], "setup_refused", "{out:?}");
}
