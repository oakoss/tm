//! JSON mode: one document on stdout, nothing on stderr (ADR 0011).

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::{Value, json};

/// `tm` outside any repo file, with a home of its own.
fn tm(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let scratch = crate::support::Scratch::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    command
        .args(args)
        .current_dir(&scratch.0)
        .env("TM_HOME", scratch.home())
        .env_remove("TM_JSON");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("tm binary should start")
}

/// The one document on stdout, with nothing on stderr.
fn document(output: &Output) -> Value {
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_usage_error_is_a_document_and_exits_2() {
    let output = tm(&["scheme", "edit", "--json"], &[]);
    assert_eq!(output.status.code(), Some(2));
    let doc = document(&output);
    assert_eq!(doc["error"], "usage");
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["warnings"], json!([]));
    assert!(doc["message"].as_str().unwrap().contains("edit"), "{doc}");
}

#[test]
fn the_version_is_a_document_naming_it() {
    let doc = document(&tm(&["--version", "--json"], &[]));
    assert_eq!(doc["data"], json!({ "version": env!("CARGO_PKG_VERSION") }));
}

#[test]
fn a_usage_error_names_the_missing_arguments() {
    let doc = document(&tm(&["handoff", "X-1", "--json"], &[]));
    assert_eq!(
        doc["message"],
        "the following required arguments were not provided: --to <AGENT>, <NOTE>"
    );
}

#[test]
fn next_refuses_paths_with_peek_since_a_peek_takes_no_claim() {
    let doc = document(&tm(&["next", "--peek", "--paths", "src/**", "--json"], &[]));
    assert_eq!(doc["error"], "usage");
    assert!(
        doc["message"].as_str().unwrap().contains("--paths"),
        "{doc}"
    );
}

#[test]
fn the_version_without_json_is_text() {
    let output = tm(&["--version"], &[]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, format!("tm {}\n", env!("CARGO_PKG_VERSION")));
}

#[test]
fn a_usage_error_carries_clap_s_tip_and_the_help_that_applies() {
    let doc = document(&tm(&["list", "--limt", "3", "--json"], &[]));
    assert_eq!(doc["tip"], "a similar argument exists: '--limit'");
    assert_eq!(doc["fix"], "tm list --help");
}

#[test]
fn a_usage_error_in_text_ends_with_what_to_run() {
    let output = tm(&["close", "TM-1"], &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "error: unrecognized subcommand 'close'\n\nUsage: tm [OPTIONS] [COMMAND]\n\n  fix: tm move TM-1 done\n"
    );
}

#[test]
fn a_command_group_given_nothing_prints_its_help_alone() {
    let output = tm(&["finding"], &[]);
    assert_eq!(output.status.code(), Some(2));
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains("Usage: tm finding"), "{said}");
    assert!(!said.contains("fix:"), "{said}");
}

#[test]
fn a_usage_error_keeps_the_values_clap_allows() {
    let doc = document(&tm(&["setup", "bogus", "--json"], &[]));
    assert_eq!(
        doc["message"],
        "invalid value 'bogus' for '<HARNESS>' [possible values: claude, codex]"
    );
}

#[test]
fn a_hook_that_fails_to_parse_under_json_says_why_in_text() {
    for (args, envs) in [
        (&["hook", "pre-edit"][..], &[("TM_JSON", "1")][..]),
        (&["--json", "hook", "pre-edit"], &[]),
    ] {
        let output = tm(args, envs);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let said = String::from_utf8(output.stderr).unwrap();
        assert!(said.contains("<HARNESS>"), "{args:?}: {said}");
    }
}

#[test]
fn json_mode_stays_on_where_no_hook_runs() {
    for args in [
        &["--json", "--", "hook"][..],
        &["--json", "-V", "hook"],
        &["--json", "--help", "hook"],
        &["--json", "-hV", "hook"],
        &["--json", "--bogus", "hook"],
        &["--json", "--json", "hook", "pre-edit", "claude"],
    ] {
        document(&tm(args, &[]));
    }
}

#[test]
fn a_hook_still_accepts_json_after_its_action() {
    let scratch = crate::support::Scratch::new();
    let output = crate::support::tm_piped(
        &scratch,
        &scratch.0,
        &["hook", "pre-edit", "claude", "--json"],
        r#"{"tool_input":{"file_path":"/x"}}"#,
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn tm_json_selects_json_mode_without_the_flag() {
    let output = tm(&["scheme", "show"], &[("TM_JSON", "1")]);
    assert!(output.status.success());
    assert_eq!(document(&output)["data"]["name"], "default");
}

#[test]
fn help_and_bare_tm_are_documents_in_json_mode() {
    let mut helps = Vec::new();
    for args in [&["--json"][..], &["--help", "--json"][..]] {
        let output = tm(args, &[]);
        assert!(output.status.success(), "{args:?}");
        let help = document(&output)["data"]["help"]
            .as_str()
            .unwrap()
            .to_owned();
        for heading in ["\nEveryday:\n", "\nSetup and data:\n", "\nOptions:\n"] {
            assert!(help.contains(heading), "{args:?}: {help}");
        }
        assert!(!help.contains("\nCommands:\n"), "{args:?}: {help}");
        helps.push(help);
    }
    assert_eq!(helps[0], helps[1], "bare tm and tm --help print one help");
    let text = String::from_utf8(tm(&["--help"], &[]).stdout).unwrap();
    assert_eq!(
        text.trim_end(),
        helps[1].trim_end(),
        "the text and JSON helps"
    );
}

#[test]
fn tm_help_help_keeps_its_own_usage_under_the_grouped_listing() {
    let output = tm(&["help", "help"], &[]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Usage: tm help [COMMAND]..."), "{text}");
    for listing in ["\nCommands:\n", "\nEveryday:\n"] {
        assert!(!text.contains(listing), "{text}");
    }
}

#[test]
fn a_refusal_is_a_document_on_stdout_and_exits_1() {
    let scratch =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tm-json-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    // A repo of its own, so init reaches the home check wherever the build is.
    let made = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&scratch)
        .status()
        .unwrap();
    assert!(made.success());
    let output = Command::new(env!("CARGO_BIN_EXE_tm"))
        .args(["init", "--json"])
        .current_dir(&scratch)
        .env("TM_HOME", "relative/home")
        .env_remove("TM_JSON")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&scratch);
    assert_eq!(output.status.code(), Some(1));
    let doc = document(&output);
    assert_eq!(doc["error"], "no_home", "{doc}");
    assert!(doc.get("data").is_none());
}

#[test]
fn a_missing_subcommand_is_a_usage_error() {
    let text = tm(&["git"], &[]);
    assert_eq!(text.status.code(), Some(2));
    let json = tm(&["git"], &[("TM_JSON", "1")]);
    assert_eq!(json.status.code(), Some(2));
    assert_eq!(document(&json)["error"], "usage");
}

#[test]
fn output_that_cannot_be_written_fails() {
    let scratch = crate::support::Scratch::new();
    for (args, redirect, code) in [
        ("scheme show --json", " 1</dev/null", 1),
        ("scheme show", " 1</dev/null", 1),
        ("scheme show", " >/dev/null", 0),
    ] {
        let status = Command::new("sh")
            .args([
                "-c",
                &format!("\"$0\" {args}{redirect}"),
                env!("CARGO_BIN_EXE_tm"),
            ])
            .current_dir(&scratch.0)
            .env("TM_HOME", scratch.home())
            .env_remove("TM_JSON")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code), "{args}{redirect}");
    }
}

#[test]
fn text_mode_errors_go_to_stderr() {
    let output = tm(&["scheme", "frobnicate"], &[]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Usage"));
}
