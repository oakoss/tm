//! A field given to edit, create or move as its own flag, such as
//! `--priority low`, read as `--set priority=low`; one that cannot be is
//! refused with the command line rewritten.

use std::ffi::OsString;

use clap::parser::ValueSource;
use clap::{Arg, ArgAction, ArgMatches, Command};
use tm_core::scheme::Scheme;

use crate::edit;
use crate::error::CliError;
use crate::fields::quoted;

/// The commands that take a field as a flag.
const COMMANDS: [&str; 3] = ["edit", "create", "move"];

/// The field `tm plan` records from a file.
const PLAN: &str = "plan";

/// Starts the id of each hidden flag that accepts a field.
const PREFIX: &str = "field:";

/// The fields `--set` writes, by name.
fn settable() -> Vec<String> {
    Scheme::built_in()
        .fields
        .into_iter()
        .filter(|f| !f.derived && edit::own_flag(&f.name).is_ok())
        .map(|f| f.name)
        .collect()
}

/// The field `flag`, such as `--description-file`, would read from a file on
/// one of [`COMMANDS`].
pub(crate) fn from_file(flag: &str) -> Option<String> {
    let name = flag.strip_prefix("--")?.strip_suffix("-file")?;
    let settable = settable().into_iter().find(|field| field == name);
    settable.filter(|name| name != PLAN && name != "status")
}

/// `args` with each field given as its own flag to edit, create or move as the
/// `--set` it means. Left as typed, for clap and [`refused`]: a flag the
/// command has, one with no value, any after `--`, the Status of an Issue that
/// exists, which `tm move` takes, and a plan, whose value reads as a file.
pub(crate) fn as_set(cli: &Command, args: Vec<OsString>) -> Vec<OsString> {
    let Some(at) = (1..args.len()).find(|&at| !args[at].to_string_lossy().starts_with('-')) else {
        return args;
    };
    let Some(sub) = (COMMANDS.iter().find(|name| args[at] == **name))
        .and_then(|name| cli.find_subcommand(name))
    else {
        return args;
    };
    let fields: Vec<(String, String)> = (settable().into_iter())
        .filter(|name| name != PLAN && (name != "status" || sub.get_name() == "create"))
        .map(|name| (format!("--{}", name.replace('_', "-")), name))
        .filter(|(flag, _)| {
            !sub.get_arguments()
                .any(|arg| arg.get_long() == flag.get(2..))
        })
        .collect();
    let mut read = args[..=at].to_vec();
    let mut rest = args[at + 1..].iter().peekable();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            read.push(arg.clone());
            break;
        }
        let word = arg.to_str().unwrap_or_default();
        let (flag, joined) = word
            .split_once('=')
            .map_or((word, None), |(flag, value)| (flag, Some(value)));
        let field = fields.iter().find(|(name, _)| name == flag);
        let value = match joined {
            Some(value) => Some(value).filter(|value| !value.is_empty()),
            None if field.is_some() => (rest)
                .next_if(|next| next.to_str().is_some_and(is_value))
                .and_then(|next| next.to_str()),
            None => None,
        };
        match (field, value) {
            (Some((_, name)), Some(value)) => {
                read.extend(["--set".into(), format!("{name}={value}").into()]);
            }
            _ => read.push(arg.clone()),
        }
    }
    read.extend(rest.cloned());
    read
}

/// Whether `word` after a flag is its value: `-` for stdin and a list item's
/// `- text` are, and another flag or nothing is not.
fn is_value(word: &str) -> bool {
    let flag = |rest: &str| rest.starts_with(|c: char| !c.is_whitespace());
    !word.is_empty() && !word.strip_prefix('-').is_some_and(flag)
}

/// `sub` with each settable field its own optional flag, and nothing it
/// requires but its first positional, the Issue, so the line parses as typed.
fn accepting_fields(mut sub: Command) -> Command {
    let longs: Vec<String> = sub
        .get_arguments()
        .filter_map(|arg| arg.get_long().map(str::to_owned))
        .collect();
    // clap takes only static names; this runs once, as tm exits refusing.
    let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    for name in settable() {
        let long = name.replace('_', "-");
        if !longs.contains(&long) {
            sub = sub.arg(
                Arg::new(leak(format!("{PREFIX}{name}")))
                    .long(leak(long))
                    .num_args(0..=1)
                    .default_missing_value("")
                    .action(ArgAction::Append)
                    .hide(true),
            );
        }
    }
    let groups: Vec<String> = sub.get_groups().map(|g| g.get_id().to_string()).collect();
    for id in groups {
        sub = sub.mut_group(id, |group| group.required(false));
    }
    let issue = sub
        .get_arguments()
        .find(|arg| arg.is_positional())
        .map(|arg| arg.get_id().to_string());
    let required: Vec<String> = sub
        .get_arguments()
        .filter(|arg| arg.is_required_set() && Some(arg.get_id().to_string()) != issue)
        .map(|arg| arg.get_id().to_string())
        .collect();
    for id in required {
        sub = sub.mut_arg(id, |arg| arg.required(false));
    }
    sub
}

fn occurrences(matches: &ArgMatches, id: &str) -> Vec<Vec<String>> {
    matches.get_raw_occurrences(id).map_or_default(|all| {
        all.map(|values| values.map(|v| v.to_string_lossy().into_owned()).collect())
            .collect()
    })
}

/// The refused line as clap parsed it the second time.
struct Parsed {
    positionals: Vec<String>,
    /// Each field given as a flag, with each use's value; empty is none.
    fields: Vec<(String, Vec<Option<String>>)>,
    /// Every other option given: its long name and each use's values.
    options: Vec<(String, Vec<Vec<String>>)>,
}

/// `flag` with `value`, joined by = when it starts with -, as clap needs.
fn option(flag: &str, value: &str) -> Vec<String> {
    if value.starts_with('-') {
        vec![quoted(&format!("{flag}={value}"))]
    } else {
        vec![flag.to_owned(), quoted(value)]
    }
}

impl Parsed {
    fn read(def: &Command, matches: &ArgMatches) -> Self {
        let mut parsed = Self {
            positionals: Vec::new(),
            fields: Vec::new(),
            options: Vec::new(),
        };
        for arg in def.get_arguments() {
            let id = arg.get_id().as_str();
            if matches.value_source(id) != Some(ValueSource::CommandLine) {
                continue;
            }
            let given = occurrences(matches, id);
            if let Some(name) = id.strip_prefix(PREFIX) {
                let values = given
                    .into_iter()
                    // No Status is read from stdin by the move it becomes.
                    .map(|values| {
                        values
                            .into_iter()
                            .next()
                            .filter(|v| !v.is_empty() && (v != "-" || name != "status"))
                    })
                    .collect();
                parsed.fields.push((name.to_owned(), values));
            } else if arg.is_positional() {
                parsed.positionals.extend(given.into_iter().flatten());
            } else if let Some(long) = arg.get_long() {
                let values = if arg.get_action().takes_values() {
                    given
                } else {
                    vec![Vec::new()]
                };
                parsed.options.push((long.to_owned(), values));
            }
        }
        parsed
    }

    /// `--set` for each use of each field but `except`.
    fn sets(&self, except: Option<&str>) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(name, _)| Some(name.as_str()) != except)
            .flat_map(|(name, values)| {
                values.iter().flat_map(move |value| {
                    let pair = value.as_ref().map_or_else(
                        || quoted(&format!("{name}=<value>")),
                        |v| quoted(&format!("{name}={v}")),
                    );
                    ["--set".to_owned(), pair]
                })
            })
            .collect()
    }

    fn options(&self) -> Vec<String> {
        self.options
            .iter()
            .flat_map(|(long, uses)| {
                uses.iter().flat_map(move |values| {
                    let flag = format!("--{long}");
                    if values.is_empty() {
                        return vec![flag];
                    }
                    values.iter().flat_map(|v| option(&flag, v)).collect()
                })
            })
            .collect()
    }

    /// The `tm plan` an edit given only a plan's file becomes.
    fn as_plan(&self) -> Option<Vec<String>> {
        let ([issue], [(_, files)]) = (&self.positionals[..], &self.fields[..]) else {
            return None;
        };
        let [Some(file)] = &files[..] else {
            return None;
        };
        self.options
            .iter()
            .all(|(long, _)| long == "json")
            .then(|| {
                let mut line = vec!["plan".to_owned(), quoted(issue)];
                line.extend(option("--from", file));
                line.extend(self.options());
                line
            })
    }

    /// The `tm move` an edit or move given one `--status` becomes, when move
    /// takes every other option: the Status from the flag, or none when move
    /// was given its own.
    fn as_move(&self, takes: &Command) -> Option<Vec<String>> {
        let [(_, values)] = &self
            .fields
            .iter()
            .filter(|(n, _)| n == "status")
            .collect::<Vec<_>>()[..]
        else {
            return None;
        };
        let [value] = &values[..] else {
            return None;
        };
        let movable = self.options.iter().all(|(long, _)| {
            takes
                .get_arguments()
                .any(|arg| arg.get_long() == Some(long.as_str()))
        });
        let status = match (value, self.positionals.len()) {
            (Some(value), 1) => Some(quoted(value)),
            (None, 1) => Some(quoted("<status>")),
            (None, 2) => None,
            _ => return None,
        };
        movable.then(|| {
            let mut line = vec!["move".to_owned()];
            line.extend(self.positionals.iter().map(|p| quoted(p)));
            line.extend(self.sets(Some("status")));
            line.extend(self.options());
            line.extend(status);
            line
        })
    }
}

/// A field flag [`as_set`] left as typed: a usage error whose fix, when one can
/// be built, is the line that does what was typed. `None` leaves clap's error.
pub(crate) fn refused(cli: Command, args: &[String], flag: &str) -> Option<CliError> {
    let field = flag.strip_prefix("--")?.replace('-', "_");
    let command = args
        .iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))?
        .clone();
    // After `--` the person gave the flag as a word, which clap's error says.
    let as_flag = args.iter().take_while(|arg| *arg != "--").any(|arg| {
        arg.strip_prefix(flag)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
    });
    if !as_flag || !COMMANDS.contains(&command.as_str()) || !settable().contains(&field) {
        return None;
    }
    let elsewhere = match field.as_str() {
        PLAN => Some("a plan is a file's text, recorded with tm plan ISSUE --from FILE"),
        "status" if command != "create" => Some("the Status changes with tm move ISSUE STATUS"),
        _ => None,
    };
    let message = if let Some(how) = elsewhere {
        format!("tm {command} has no {flag} flag; {how}")
    } else {
        let clears = command == "edit" && ["assignee", "description"].contains(&field.as_str());
        let clear = clears.then(|| format!("; --unset {field} clears it"));
        format!(
            "{flag} needs a value; one starting with - is joined to it, as {flag}=VALUE{}",
            clear.unwrap_or_default()
        )
    };
    let error = CliError::new("usage", message).with("field", field.as_str());
    let mut cli = cli.mut_subcommand(&command, accepting_fields);
    let Ok(matches) = cli.try_get_matches_from_mut(args) else {
        return Some(error);
    };
    let def = cli.find_subcommand(&command)?;
    let parsed = Parsed::read(def, matches.subcommand_matches(&command)?);
    let gives = |name: &str| parsed.fields.iter().any(|(field, _)| field == name);
    // `--set` stores a plan file's name, and never changes a Status that exists.
    let line = if gives(PLAN) {
        (command == "edit").then(|| parsed.as_plan()).flatten()
    } else if gives("status") && command != "create" {
        cli.find_subcommand("move")
            .and_then(|takes| parsed.as_move(takes))
    } else {
        let mut line = vec![command.clone()];
        line.extend(parsed.positionals.iter().map(|p| quoted(p)));
        line.extend(parsed.sets(None));
        line.extend(parsed.options());
        Some(line)
    };
    Some(match line {
        Some(line) => error.fix(format!("tm {}", line.join(" "))),
        None => error,
    })
}
