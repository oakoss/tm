//! A command line clap refuses, as tm's own usage error: what is wrong, and a
//! command that helps, as every other error carries (ADR 0011).

use std::ffi::OsString;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Command, Error};

use crate::error::CliError;
use crate::field_flag;
use crate::fields::quoted;

/// Commands tm lacks that Agents type: each with the line that does it for the
/// Issue at `{}`, and the command whose help covers a longer line.
const GUESSES: [(&str, &str, &str); 3] = [
    ("comments", "tm show {} --comments all", "comment"),
    ("children", "tm list parent:{}", "list"),
    ("close", "tm move {} done", "move"),
];

/// How clap's advice to pass a flag as a word begins: tm would search for it.
const AS_A_VALUE: &str = "to pass '";

/// `err` as a usage error whose fix is what a guessed command means, else the
/// help of the command typed. `exact` is false when an argument is not UTF-8,
/// so a line built from `args` would write something else.
pub(crate) fn error(cli: &Command, err: &Error, args: &[String], exact: bool) -> CliError {
    let (message, tips) = message(&err.render().to_string());
    let guess = guessed(cli, err, args, exact);
    let fix = guess.clone().unwrap_or_else(|| help_of(cli, err, args));
    let usage = CliError::new("usage", message).fix(fix);
    match tips {
        // The nearest name is not what a known guess means.
        Some(tips) if guess.is_none() => usage.with("tip", tips),
        _ => usage,
    }
}

/// What clap prints for `err` as text, with `fix` in place of its pointer to
/// `--help`, and without its advice to pass a flag as a word.
pub(crate) fn text(err: &Error, fix: &str, tips: bool) -> String {
    let rendered = err.render().to_string();
    let mut lines: Vec<&str> = Vec::new();
    for line in rendered.lines() {
        let tip = line.trim().strip_prefix("tip: ");
        let dropped = tip.is_some_and(|tip| !tips || tip.starts_with(AS_A_VALUE));
        let blank_twice = line.is_empty() && lines.last().is_none_or(|last| last.is_empty());
        if !dropped && !blank_twice && !line.starts_with("For more information") {
            lines.push(line);
        }
    }
    format!("{}\n\n  fix: {fix}\n", lines.join("\n").trim_end())
}

fn guessed(cli: &Command, err: &Error, args: &[String], exact: bool) -> Option<String> {
    match err.kind() {
        ErrorKind::InvalidSubcommand => {}
        ErrorKind::UnknownArgument if exact => return piped_file(cli, err, args),
        _ => return None,
    }
    let mut words = args.iter().skip(1).filter(|arg| *arg != "--json");
    let typed = words.next()?;
    let (_, means, help) = GUESSES.iter().find(|(guess, ..)| guess == typed)?;
    let issue = match (words.next(), words.next()) {
        (None, _) => "<issue>",
        (Some(issue), None) if exact && !issue.starts_with('-') => issue,
        // The line would leave out the rest of what was typed.
        _ => return Some(format!("tm {help} --help")),
    };
    Some(means.replace("{}", &quoted(issue)))
}

/// The line typed with a field's file, such as `--description-file FILE` or
/// `--description-file=FILE`, piped in as the field's value; none when clap
/// would refuse that line too.
fn piped_file(cli: &Command, err: &Error, args: &[String]) -> Option<String> {
    let Some(ContextValue::String(flag)) = err.get(ContextKind::InvalidArg) else {
        return None;
    };
    let field = field_flag::from_file(flag)?;
    let joined = |arg: &str| Some(arg.strip_prefix(flag)?.strip_prefix('=')?.to_owned());
    let at = (args.iter()).position(|arg| arg == flag || joined(arg).is_some())?;
    let (file, end) = match joined(&args[at]) {
        Some(file) => (file, at + 1),
        None => (args.get(at + 1)?.clone(), at + 2),
    };
    if file.is_empty() || file.starts_with('-') {
        return None;
    }
    let mut line = args.to_vec();
    line.splice(at..end, [format!("--{field}"), "-".to_owned()]);
    let from_stdin = line.iter().filter(|arg| *arg == "-" || arg.ends_with("=-"));
    if from_stdin.count() > 1 {
        return None;
    }
    let read = field_flag::as_set(cli, line.iter().map(OsString::from).collect());
    cli.clone().try_get_matches_from(read).ok()?;
    let typed: Vec<String> = line.iter().skip(1).map(|arg| quoted(arg)).collect();
    Some(format!("tm {} < {}", typed.join(" "), quoted(&file)))
}

/// `--help` of the innermost command `args` names, or of the one clap says is
/// close to a name it does not know.
fn help_of(cli: &Command, err: &Error, args: &[String]) -> String {
    let mut path = vec!["tm"];
    let mut at = cli;
    for word in args.iter().skip(1).filter(|arg| !arg.starts_with('-')) {
        let Some(sub) = at.find_subcommand(word) else {
            break;
        };
        path.push(sub.get_name());
        at = sub;
    }
    let close = match err.get(ContextKind::SuggestedSubcommand) {
        Some(ContextValue::String(name)) => Some(name),
        // clap lists the nearest last.
        Some(ContextValue::Strings(names)) => names.last(),
        _ => None,
    };
    path.extend(close.map(String::as_str));
    format!("{} --help", path.join(" "))
}

/// Clap's rendered error as one line, and its tips: its message, then what it
/// names, such as missing arguments, from the indented lines after it; a blank
/// line, then the tips.
fn message(rendered: &str) -> (String, Option<String>) {
    let mut lines = rendered.lines();
    let first = lines.next().unwrap_or_default();
    let message = first.strip_prefix("error: ").unwrap_or(first);
    let named: Vec<&str> = lines
        .by_ref()
        .take_while(|line| line.starts_with("  "))
        .map(str::trim)
        .collect();
    let tips: Vec<&str> = lines
        .filter_map(|line| line.trim().strip_prefix("tip: "))
        .filter(|tip| !tip.starts_with(AS_A_VALUE))
        .collect();
    let message = if named.is_empty() {
        message.to_owned()
    } else {
        format!("{message} {}", named.join(", "))
    };
    (message, (!tips.is_empty()).then(|| tips.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(args: &[&str]) -> (Error, CliError) {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut cli = crate::cli();
        // As main reads a line.
        let read = field_flag::as_set(&cli, args.iter().map(OsString::from).collect());
        let err = cli.try_get_matches_from_mut(read).unwrap_err();
        let usage = error(&cli, &err, &args, true);
        (err, usage)
    }

    #[test]
    fn no_line_is_built_from_an_argument_that_is_not_utf_8() {
        for (args, fix) in [
            (
                &[
                    "tm",
                    "edit",
                    "X-1",
                    "--label",
                    "\u{fffd}",
                    "--title-file",
                    "f",
                ][..],
                "tm edit --help",
            ),
            (&["tm", "close", "\u{fffd}"], "tm move --help"),
        ] {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            let mut cli = crate::cli();
            let err = cli.try_get_matches_from_mut(&args).unwrap_err();
            let usage = error(&cli, &err, &args, false);
            assert_eq!(usage.fix.as_deref(), Some(fix), "{args:?}");
        }
    }

    #[test]
    fn a_usage_error_names_a_command_that_helps() {
        for (args, fix) in [
            (
                &["tm", "comments", "TM-1"][..],
                "tm show TM-1 --comments all",
            ),
            (&["tm", "--json", "children", "TM-1"], "tm list parent:TM-1"),
            (&["tm", "close", "TM-1", "--json"], "tm move TM-1 done"),
            (&["tm", "close"], "tm move '<issue>' done"),
            (&["tm", "close", "TM-1", "TM-2"], "tm move --help"),
            (&["tm", "close", "--reason", "x", "TM-1"], "tm move --help"),
            (&["tm", "comments", "add", "TM-1", "x"], "tm comment --help"),
            (&["tm", "children", "--all"], "tm list --help"),
            (&["tm", "lst"], "tm list --help"),
            (&["tm", "lis"], "tm list --help"),
            (&["tm", "crate"], "tm create --help"),
            (&["tm", "frobnicate", "list"], "tm --help"),
            (&["tm", "frobnicate"], "tm --help"),
            (&["tm", "finding", "ad", "x"], "tm finding add --help"),
            (&["tm", "finding", "frobnicate"], "tm finding --help"),
            (&["tm", "show", "TM-1", "--foo"], "tm show --help"),
            (&["tm", "search", "--limt", "3"], "tm list --help"),
            (&["tm", "handoff", "TM-1"], "tm handoff --help"),
            (&["tm", "setup", "bogus"], "tm setup --help"),
        ] {
            assert_eq!(refused(args).1.fix.as_deref(), Some(fix), "{args:?}");
        }
    }

    #[test]
    fn a_fields_file_is_piped_in_when_the_line_would_work() {
        for (args, fix) in [
            (
                &[
                    "tm",
                    "edit",
                    "TM-1",
                    "--description-file",
                    "a b.md",
                    "--label",
                    "x",
                ][..],
                "tm edit TM-1 --description - --label x < 'a b.md'",
            ),
            (
                &[
                    "tm",
                    "edit",
                    "X-1",
                    "--set",
                    "title=a b",
                    "--description-file",
                    "f",
                ],
                "tm edit X-1 --set 'title=a b' --description - < f",
            ),
            (
                &[
                    "tm",
                    "edit",
                    "X-1",
                    "--description-file=a b",
                    "--label",
                    "x",
                ],
                "tm edit X-1 --description - --label x < 'a b'",
            ),
            (
                &["tm", "edit", "X-1", "--description-file="],
                "tm edit --help",
            ),
            (
                &["tm", "edit", "X-1", "--description-file=-"],
                "tm edit --help",
            ),
            (
                &["tm", "edit", "TM-1", "--description-file"],
                "tm edit --help",
            ),
            (
                &["tm", "edit", "TM-1", "--description-file", "--json"],
                "tm edit --help",
            ),
            (
                &["tm", "edit", "TM-1", "--status-file", "f"],
                "tm edit --help",
            ),
            (
                &[
                    "tm",
                    "edit",
                    "X-1",
                    "--title",
                    "-",
                    "--description-file",
                    "f",
                ],
                "tm edit --help",
            ),
            (
                &[
                    "tm",
                    "edit",
                    "X-1",
                    "--description-file",
                    "f",
                    "--title-file",
                    "t",
                ],
                "tm edit --help",
            ),
            (
                &["tm", "edit", "TM-1", "--plan-file", "p.md"],
                "tm edit --help",
            ),
            (
                &["tm", "show", "TM-1", "--title-file", "x"],
                "tm show --help",
            ),
        ] {
            assert_eq!(refused(args).1.fix.as_deref(), Some(fix), "{args:?}");
        }
    }

    #[test]
    fn a_usage_message_names_what_clap_lists_and_keeps_its_useful_tips() {
        let said = |args: &[&str]| message(&refused(args).0.render().to_string());
        assert_eq!(
            said(&["tm", "handoff", "X-1"]),
            (
                "the following required arguments were not provided: --to <AGENT>, <NOTE>".into(),
                None
            )
        );
        assert_eq!(
            said(&["tm", "list", "--limt", "3"]),
            (
                "unexpected argument '--limt' found".into(),
                Some("a similar argument exists: '--limit'".into())
            )
        );
        let (_, tip) = said(&["tm", "show", "TM-1", "--foo"]);
        assert_eq!(tip, None, "tm would take the flag as a word");
    }

    #[test]
    fn the_text_ends_with_the_fix() {
        let shown = |args: &[&str]| {
            let (err, usage) = refused(args);
            text(
                &err,
                usage.fix.as_deref().unwrap(),
                usage.details.contains_key("tip"),
            )
        };
        assert_eq!(
            shown(&["tm", "show", "TM-1", "--foo"]),
            "error: unexpected argument '--foo' found\n\nUsage: tm show <ISSUE>\n\n  fix: tm show --help\n"
        );
        assert_eq!(
            shown(&["tm", "close", "TM-1"]),
            "error: unrecognized subcommand 'close'\n\nUsage: tm [OPTIONS] [COMMAND]\n\n  fix: tm move TM-1 done\n"
        );
        assert!(
            shown(&["tm", "list", "--limt", "3"]).contains("a similar argument exists: '--limit'")
        );
    }
}
