//! `tm guide` and the habit lines in help: how to work with tm, from the
//! binary itself.

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, git, initialized, text, tm, tm_command};

/// `tm` in a directory no repo or Workspace reaches.
fn elsewhere(scratch: &Scratch, args: &[&str]) -> String {
    let dir = scratch.home().join("elsewhere");
    fs::create_dir_all(&dir).unwrap();
    let out = tm_command()
        .args(args)
        .current_dir(&dir)
        .env("TM_HOME", scratch.home())
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    text(&out.stdout)
}

#[test]
fn the_guide_prints_anywhere_in_text_and_json() {
    let scratch = Scratch::new();
    let guide = elsewhere(&scratch, &["guide"]);
    assert!(guide.starts_with("How to work with tm\n"), "{guide}");
    for command in [
        "\nClaims\n",
        "  tm heartbeat ",
        "  tm claims ",
        "  tm release KEY ",
        "  tm setup claude ",
    ] {
        assert!(guide.contains(command), "{command:?} in {guide}");
    }
    let doc: Value = serde_json::from_str(&elsewhere(&scratch, &["--json", "guide"])).unwrap();
    assert_eq!(doc["data"]["guide"].as_str(), Some(guide.as_str()));
    assert!(
        elsewhere(&scratch, &["--help"]).contains("\n  guide "),
        "tm --help lists it"
    );
}

#[test]
fn move_help_points_at_the_statuses_tm_show_lists() {
    let scratch = Scratch::new();
    let help = elsewhere(&scratch, &["move", "--help"]);
    assert!(
        help.contains("`tm show ISSUE` lists those it can move to"),
        "{help}"
    );
    assert!(
        help.contains("tm leaves both to you"),
        "the detail past its first line: {help}"
    );
}

#[test]
fn comment_and_edit_help_carry_their_habit() {
    let scratch = Scratch::new();
    let comment = elsewhere(&scratch, &["comment", "--help"]);
    assert!(
        comment.contains("Comments keep a dated trail an edit would overwrite"),
        "{comment}"
    );
    let edit = elsewhere(&scratch, &["edit", "--help"]);
    assert!(
        edit.contains("The description holds the current plan"),
        "{edit}"
    );
}

/// `tm --json` as the Agent `claude` writing for `jace`, with `input` on
/// stdin.
fn as_claude(scratch: &Scratch, repo: &Path, args: &[&str], input: &str) -> Output {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = tm_command()
        .arg("--json")
        .args(args)
        .current_dir(repo)
        .env("TM_HOME", scratch.home())
        .env("TM_ACTOR", "jace")
        .env("TM_AGENT", "claude")
        .env("GIT_CONFIG_GLOBAL", scratch.git_config())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that never reads stdin may exit before the write.
    let written = child.stdin.take().unwrap().write_all(input.as_bytes());
    if let Err(err) = written {
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe, "{err}");
    }
    child.wait_with_output().unwrap()
}

/// Every command the guide prints runs as printed, in order, with KEY,
/// OTHER, TEXT, AGENT, BATCH, COMMENT, CHECK, GATE and
/// FINDING filled in: an Agent runs all but the bare
/// `tm undo` and `tm setup`, which the guide gives to a human, who
/// confirms the setup with --yes here as no terminal asks. A shell
/// redirection ends the command; the text it would pipe in is given on stdin.
#[test]
fn every_command_in_the_guide_runs_as_printed() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    for title in ["the work", "after it"] {
        store.create_issue(&jace, project, "task", title).unwrap();
    }
    drop(store);
    // For tm shipped.
    fs::create_dir(repo.join(".changeset")).unwrap();
    fs::write(repo.join(".changeset/README.md"), "").unwrap();
    git(&scratch, &repo, &["add", ".changeset"]);
    git(&scratch, &repo, &["commit", "--quiet", "-m", "bump files"]);

    let guide = elsewhere(&scratch, &["guide"]);
    let mut batch = String::new();
    let mut comment = String::new();
    let mut check = String::new();
    let mut gate = String::new();
    let mut finding = String::new();
    let mut ran = Vec::new();
    for line in guide.lines().map(str::trim_start) {
        let Some(command) = line.strip_prefix("tm ") else {
            continue;
        };
        let words: Vec<String> = command
            .split("  ")
            .next()
            .unwrap()
            .split_whitespace()
            .take_while(|word| !word.starts_with('<'))
            .map(|word| match word {
                "KEY" => "TM-1".to_owned(),
                "OTHER" => "TM-2".to_owned(),
                "TEXT" => "found".to_owned(),
                // Handed to itself, so the Agent's later edits stay its own.
                "AGENT" => "claude".to_owned(),
                "BATCH" => batch.clone(),
                "COMMENT" => comment.clone(),
                "CHECK" => check.clone(),
                "GATE" => gate.clone(),
                "FINDING" => finding.clone(),
                word => word.replace("KEY", "TM-1"),
            })
            .collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let out = if words == ["undo"] {
            tm(&scratch, &repo, &["--json", "undo"])
        } else if let ["setup", harness] = words.as_slice() {
            tm(&scratch, &repo, &["--json", "setup", harness, "--yes"])
        } else {
            as_claude(&scratch, &repo, &words, "some text\n")
        };
        assert!(out.status.success(), "tm {}: {out:?}", words.join(" "));
        // The receiver takes a handoff, as the guide says, before working on.
        if words.first() == Some(&"handoff") {
            let taken = as_claude(&scratch, &repo, &["start", "TM-1"], "");
            assert!(taken.status.success(), "{taken:?}");
        }
        if words.first() == Some(&"ask") {
            let answered = tm(&scratch, &repo, &["--json", "answer", "TM-1", "yes"]);
            assert!(answered.status.success(), "{answered:?}");
            let resumed = as_claude(&scratch, &repo, &["start", "TM-1"], "");
            assert!(resumed.status.success(), "{resumed:?}");
        }
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        if let Some(written) = doc["data"]["batch"].as_str() {
            batch = written.to_owned();
        }
        if let Some(written) = doc["data"]["comment"]["id"].as_str() {
            comment = written.to_owned();
        }
        if let Some(written) = doc["data"]["check"]["id"].as_str() {
            check = written.to_owned();
        }
        if let Some(written) = doc["data"]["gate"]["id"].as_str() {
            gate = written.to_owned();
        }
        if let Some(written) = doc["data"]["finding"]["id"].as_str() {
            finding = written.to_owned();
        }
        ran.push(words.join(" "));
    }
    assert!(ran.iter().any(|run| run.starts_with("undo ")), "{ran:?}");
    assert!(ran.len() >= 12, "{ran:?}");
}
