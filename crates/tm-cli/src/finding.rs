//! `tm finding` and `tm findings`: what reviews said about the code, and how
//! each point was settled (ADR 0024).

use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::ProjectId;
use tm_core::finding::{Finding, Lines, MAX_QUOTED_LINES, Place, Severity, State};
use tm_store::{FindingView, NewIssue, Store};
use uuid::Uuid;

use crate::error::CliError;
use crate::fields;
use crate::here::{self, Here};
use crate::identity::Identity;
use crate::output::{Output, id_by_part, id_has_part, printable, short};

/// A Finding's first line as a list shows it, in bytes.
const LINE_BYTES: usize = 100;

/// The longest title a deferral makes from a Finding's text, in bytes.
const TITLE_BYTES: usize = 80;

#[derive(clap::Subcommand)]
pub(crate) enum FindingCommand {
    /// Record a Finding, open until it is settled.
    ///
    /// One the Project already holds, by its text and first path, is not
    /// added twice; one that was fixed is open again.
    Add(Add),
    /// Show a Finding in full.
    Show {
        /// The Finding's id, as tm findings lists it.
        id: String,
    },
    /// Record that the code changed to answer it.
    Fix {
        /// The Finding's id, as tm findings lists it.
        id: String,
        /// The commit that fixed it.
        #[arg(long)]
        commit: Option<String>,
    },
    /// Record that it was wrong, and why.
    Rebut {
        /// The Finding's id, as tm findings lists it.
        id: String,
        /// Why it was wrong.
        reason: String,
    },
    /// Record that it is right and left alone on purpose, and why.
    Accept {
        /// The Finding's id, as tm findings lists it.
        id: String,
        /// Why it is left alone.
        reason: String,
    },
    /// Hand it to an Issue: one that exists, or a new one.
    Defer(Defer),
    /// Open a settled Finding again.
    Reopen {
        /// The Finding's id, as tm findings lists it.
        id: String,
    },
}

#[derive(clap::Args)]
pub(crate) struct Add {
    /// What is wrong, or - to read it from stdin.
    text: String,
    /// Where it is, as path, path:12 or path:12-15 from the repository root;
    /// repeat it for each place, the main one first.
    #[arg(long = "at", value_name = "PLACE", required = true, value_parser = place)]
    at: Vec<Place>,
    /// Keep the text of the lines given, read from the working tree; leave it
    /// out when they hold a secret, as the log is permanent.
    #[arg(long)]
    quote: bool,
    /// The Issue under review.
    #[arg(long)]
    issue: Option<String>,
    /// The commit reviewed.
    #[arg(long)]
    commit: Option<String>,
    /// critical, high, medium or low.
    #[arg(long, value_parser = severity)]
    severity: Option<Severity>,
    /// The general rule it is an instance of.
    #[arg(long)]
    class: Option<String>,
    /// How to fix it.
    #[arg(long)]
    suggestion: Option<String>,
    /// Who raised it, such as codex; repeat it for each.
    #[arg(long = "reviewer")]
    reviewers: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct Defer {
    /// The Finding's id, as tm findings lists it.
    id: String,
    /// The Issue that carries it.
    #[arg(long, conflicts_with_all = ["issue_type", "title"], required_unless_present = "issue_type")]
    issue: Option<String>,
    /// Create an Issue of this type to carry it, derived from the one under
    /// review.
    #[arg(long = "type")]
    issue_type: Option<String>,
    /// The new Issue's title; the Finding's first line when not given.
    #[arg(long, requires = "issue_type")]
    title: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct Findings {
    /// Words every listed Finding holds.
    words: Vec<String>,
    /// Only those on this Issue.
    #[arg(long)]
    issue: Option<String>,
    /// Only those in this file, or under this directory.
    #[arg(long)]
    path: Option<String>,
    /// Those in this state instead of the open ones, or all.
    #[arg(long, value_parser = ["open", "fixed", "rebutted", "accepted", "deferred", "all"], default_value = "open")]
    state: String,
    /// Only those of this severity: critical, high, medium or low.
    #[arg(long, value_parser = severity)]
    severity: Option<Severity>,
}

fn severity(given: &str) -> Result<Severity, String> {
    let mut all = Severity::ALL.into_iter();
    all.find(|severity| severity.as_str() == given)
        .ok_or_else(|| {
            let valid = Severity::ALL.map(Severity::as_str);
            format!("it must be one of {}", valid.join(", "))
        })
}

/// `path`, `path:12` or `path:12-15`, a colon after it dropped, as `grep -n`
/// ends one.
fn place(given: &str) -> Result<Place, String> {
    let given = given.trim_end_matches(':');
    let lines = given.rsplit_once(':').and_then(|(path, lines)| {
        let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
        let lines = Lines {
            first: first.parse().ok()?,
            last: last.parse().ok()?,
        };
        Some((path, lines))
    });
    let (path, lines) = match lines {
        Some((path, lines)) => (path, Some(lines)),
        None => (given, None),
    };
    // Lines left on the path, a mistyped range or a compiler's
    // path:line:column, would file it under a path nobody looks up.
    if let Some((file, left)) = path.rsplit_once(':')
        && left.starts_with(|c: char| c.is_ascii_digit())
        && (left.chars()).all(|c| c.is_ascii_digit() || matches!(c, '-' | ',' | '.'))
    {
        return Err(match lines {
            Some(_) => format!("names a column too; give {file}:{left}"),
            None => format!("{left} is not a line or a range; give {file}:12 or {file}:12-15"),
        });
    }
    Ok(Place {
        path: tm_core::paths::normalize(path)?,
        lines,
        quoted: None,
    })
}

/// The Findings of the mapped Project that `which` could name.
fn pick(store: &Store, project: ProjectId, which: &str) -> Result<FindingView, CliError> {
    let findings = store.findings(project)?;
    let id = id_by_part(which, ("Finding", "in this Project"), |digits| {
        let ids = findings.iter().map(|finding| finding.id);
        Ok(ids.filter(|id| id_has_part(*id, digits)).collect())
    })?;
    (findings.into_iter().find(|finding| finding.id == id))
        .ok_or_else(|| CliError::new("not_found", format!("no Finding is {which}")))
}

pub(crate) fn run(command: FindingCommand) -> Result<Output, CliError> {
    if let FindingCommand::Show { id } = &command {
        return reading(|here| {
            let finding = pick(&here.store, here.project()?, id)?;
            shown(&here.store, &finding)
        });
    }
    here::write(|here| {
        let identity = here.writer()?;
        match write(here, command, &identity) {
            Ok(output) => Ok((output, identity.warnings)),
            Err(err) => Err(err.warned(identity.warnings)),
        }
    })
}

pub(crate) fn list(args: &Findings) -> Result<Output, CliError> {
    reading(|here| listed(here, args))
}

fn reading(read: impl FnOnce(&Here) -> Result<Output, CliError>) -> Result<Output, CliError> {
    let mut here = here::read()?;
    let mut warnings = std::mem::take(&mut here.warnings);
    let mut output = read(&here).map_err(|err| err.warned(warnings.clone()))?;
    warnings.append(&mut output.warnings);
    output.warnings = warnings;
    Ok(output)
}

fn write(here: &mut Here, command: FindingCommand, by: &Identity) -> Result<Output, CliError> {
    let project = here.project()?;
    let (id, state) = match command {
        FindingCommand::Add(args) => return add(here, args, project, by),
        FindingCommand::Defer(args) => return defer(here, &args, project, by),
        FindingCommand::Fix { id, commit } => (id, State::Fixed { commit }),
        FindingCommand::Rebut { id, reason } => (id, State::Rebutted { reason }),
        FindingCommand::Accept { id, reason } => (id, State::Accepted { reason }),
        FindingCommand::Reopen { id } => (id, State::Open),
        FindingCommand::Show { .. } => unreachable!("show writes nothing"),
    };
    let held = pick(&here.store, project, &id)?;
    settle(here, &held, state, by)
}

fn settle(
    here: &mut Here,
    held: &FindingView,
    state: State,
    by: &Identity,
) -> Result<Output, CliError> {
    let ops = here.store.settle_finding(&by.actor, held.id, state)?;
    let finding = pick(&here.store, held.project, &held.id.to_string())?;
    let verb = if ops.is_empty() { "is already" } else { "is" };
    let state = state_line(&here.store, &finding.state)?;
    let text = format!("Finding {} {verb} {state}\n", short(finding.id));
    let output = Output::new(
        text,
        json!({ "finding": view_json(&here.store, &finding)? }),
    );
    match ops.first() {
        Some(op) => here.undoable(output, op.op_id, &by.actor),
        None => Ok(output),
    }
}

fn add(here: &mut Here, args: Add, project: ProjectId, by: &Identity) -> Result<Output, CliError> {
    let issue = (args.issue.as_deref())
        .map(|reference| here.issue(reference))
        .transpose()?;
    let mut places = args.at;
    if args.quote {
        for place in &mut places {
            quote(here, place)?;
        }
    }
    // Read once all else is checked, so a mistake keeps the piped text.
    let text = if args.text == "-" {
        fields::read_stdin_text("text")?
    } else {
        args.text
    };
    let finding = Finding {
        text: text.trim().to_owned(),
        places,
        issue,
        commit: args.commit,
        severity: args.severity,
        class: args.class,
        suggestion: args.suggestion,
        reviewers: args.reviewers,
    };
    let added = (here.store).add_finding(&by.actor, project, finding, State::Open)?;
    let finding = pick(&here.store, project, &added.finding.to_string())?;
    let name = short(finding.id);
    let on = match finding.finding.issue {
        Some(issue) => format!(" on {}", issue_name(&here.store, issue)?),
        None => String::new(),
    };
    let text = match (&added.held, added.ops.is_empty()) {
        (None, _) => format!("added Finding {name}\n"),
        (Some(_), false) => format!("Finding {name}{on} is open again\n"),
        (Some(state), true) => format!(
            "Finding {name}{on} already says that, and is {}\n",
            state_line(&here.store, state)?
        ),
    };
    let data = json!({
        "finding": view_json(&here.store, &finding)?,
        "created": added.held.is_none(),
    });
    match added.ops.first() {
        Some(op) => here.undoable(Output::new(text, data), op.op_id, &by.actor),
        None => Ok(Output::new(text, data)),
    }
}

/// Fills in the text of `place`'s lines from the working tree.
fn quote(here: &Here, place: &mut Place) -> Result<(), CliError> {
    let refused = |reason: String| {
        CliError::new(
            "invalid_value",
            format!("cannot quote {}: {reason}", place.path),
        )
        .with("field", "quoted")
        .with("reason", reason)
    };
    let Some(Lines { first, last }) = place.lines else {
        return Err(refused("it names no lines, as path:12-15 does".into()));
    };
    let root =
        tm_store::workspace::repo_root(&here.found.dir)?.unwrap_or_else(|| here.found.dir.clone());
    let text =
        std::fs::read_to_string(root.join(&place.path)).map_err(|err| refused(err.to_string()))?;
    let (skip, count) = (
        first.saturating_sub(1) as usize,
        (last.saturating_sub(first) as usize).saturating_add(1),
    );
    if count > MAX_QUOTED_LINES {
        return Err(refused(format!(
            "{count} lines are over the limit of {MAX_QUOTED_LINES}"
        )));
    }
    let quoted: Vec<&str> = text.lines().skip(skip).take(count).collect();
    if quoted.len() < count {
        return Err(refused(format!("it has {} lines", text.lines().count())));
    }
    place.quoted = Some(quoted.join("\n"));
    Ok(())
}

fn defer(
    here: &mut Here,
    args: &Defer,
    project: ProjectId,
    by: &Identity,
) -> Result<Output, CliError> {
    let held = pick(&here.store, project, &args.id)?;
    if let Some(reference) = &args.issue {
        let issue = here.issue(reference)?;
        return settle(here, &held, State::Deferred { issue }, by);
    }
    let first = held.finding.text.lines().next().unwrap_or_default();
    let new = NewIssue {
        issue_type: args.issue_type.clone(),
        title: Some((args.title.clone()).unwrap_or_else(|| crate::list::cut(first, TITLE_BYTES))),
        fields: vec![("description".into(), json!(description(&held.finding)))],
        ..NewIssue::default()
    };
    let (issue, ops) = here.store.defer_finding(&by.actor, held.id, &new)?;
    let finding = pick(&here.store, project, &held.id.to_string())?;
    let state = state_line(&here.store, &finding.state)?;
    let text = format!("Finding {} is {state}\n", short(finding.id));
    let data = json!({
        "finding": view_json(&here.store, &finding)?,
        "created_issue": issue,
    });
    here.undoable(Output::new(text, data), ops[0].op_id, &by.actor)
}

/// What a new Issue says of the Finding it carries.
fn description(finding: &Finding) -> String {
    let places: Vec<String> = finding.places.iter().map(at).collect();
    let mut text = format!("{}\n\nAt {}", finding.text, places.join(", "));
    if let Some(suggestion) = &finding.suggestion {
        let _ = write!(text, "\n\nSuggested fix: {suggestion}");
    }
    text
}

fn at(place: &Place) -> String {
    match place.lines {
        None => place.path.clone(),
        Some(Lines { first, last }) if first == last => format!("{}:{first}", place.path),
        Some(Lines { first, last }) => format!("{}:{first}-{last}", place.path),
    }
}

/// `fixed in abc1234`, `accepted: why` or `deferred to TM-7`.
fn state_line(store: &Store, state: &State) -> Result<String, CliError> {
    let name = state.as_str();
    Ok(match state {
        State::Open | State::Fixed { commit: None } => name.to_owned(),
        State::Fixed {
            commit: Some(commit),
        } => format!("{name} in {}", printable(commit)),
        State::Rebutted { reason } | State::Accepted { reason } => {
            format!("{name}: {}", printable(reason))
        }
        State::Deferred { issue } => format!("{name} to {}", issue_name(store, *issue)?),
    })
}

fn issue_name(store: &Store, issue: Uuid) -> Result<String, CliError> {
    let key = store.issue(issue)?.and_then(|view| view.key);
    Ok(tm_store::shown_key(key.as_deref(), issue))
}

fn listed(here: &Here, args: &Findings) -> Result<Output, CliError> {
    let project = here.project()?;
    let issue = (args.issue.as_deref())
        .map(|reference| here.issue(reference))
        .transpose()?;
    let path = (args.path.as_deref())
        .map(tm_core::paths::normalize)
        .transpose()
        .map_err(|reason| {
            CliError::new("invalid_value", format!("the path {reason}"))
                .with("field", "path")
                .with("reason", reason)
        })?;
    let words: Vec<String> = args.words.iter().map(|word| word.to_lowercase()).collect();
    let all = here.store.findings(project)?;
    let total = all.len();
    let found: Vec<FindingView> = all
        .into_iter()
        .filter(|held| args.state == "all" || held.state.as_str() == args.state)
        .filter(|held| issue.is_none() || held.finding.issue == issue)
        .filter(|held| args.severity.is_none() || held.finding.severity == args.severity)
        .filter(|held| (path.as_deref()).is_none_or(|path| touches(&held.finding, path)))
        .filter(|held| {
            let text = searched(held).to_lowercase();
            words.iter().all(|word| text.contains(word.as_str()))
        })
        .collect();
    let mut text = String::new();
    for finding in &found {
        text.push_str(&line(&here.store, finding)?);
    }
    if found.is_empty() {
        text = match total {
            0 => "no Findings in this Project\n".to_owned(),
            n => format!("no Findings match, of {n}; --state all includes the settled ones\n"),
        };
    }
    let views: Vec<Value> = (found.iter())
        .map(|finding| view_json(&here.store, finding))
        .collect::<Result<_, _>>()?;
    Ok(Output::new(
        text,
        json!({ "findings": views, "total": total }),
    ))
}

/// Whether `finding` is in the file `path`, or in one under it.
fn touches(finding: &Finding, path: &str) -> bool {
    finding.places.iter().any(|place| {
        (place.path.strip_prefix(path)).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The text a search for words reads.
fn searched(held: &FindingView) -> String {
    let finding = &held.finding;
    let reason = match &held.state {
        State::Rebutted { reason } | State::Accepted { reason } => reason.as_str(),
        _ => "",
    };
    let mut parts = vec![finding.text.as_str(), reason];
    parts.extend(finding.class.as_deref());
    parts.extend(finding.places.iter().map(|place| place.path.as_str()));
    parts.extend(finding.reviewers.iter().map(String::as_str));
    parts.join(" ")
}

/// `3acd1d51e3fe  high  src/a.rs:12  reads the file twice  (TM-7, fixed)`.
fn line(store: &Store, held: &FindingView) -> Result<String, CliError> {
    let finding = &held.finding;
    let severity = finding.severity.map_or("-", Severity::as_str);
    let mut places = finding.places.iter().map(at);
    let place = places.next().unwrap_or_default();
    let more = match places.count() {
        0 => String::new(),
        n => format!(" +{n}"),
    };
    let first = finding.text.lines().next().unwrap_or_default();
    let mut notes = Vec::new();
    if let Some(issue) = finding.issue {
        notes.push(issue_name(store, issue)?);
    }
    if held.state != State::Open {
        notes.push(match &held.state {
            State::Deferred { .. } => state_line(store, &held.state)?,
            state => state.as_str().to_owned(),
        });
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!("  ({})", notes.join(", "))
    };
    Ok(format!(
        "{}  {severity}  {}{more}  {}{notes}\n",
        short(held.id),
        printable(&place),
        crate::list::cut(&printable(first), LINE_BYTES)
    ))
}

fn shown(store: &Store, held: &FindingView) -> Result<Output, CliError> {
    let finding = &held.finding;
    let mut text = format!(
        "Finding {}  {}\n",
        short(held.id),
        state_line(store, &held.state)?
    );
    for line in finding.text.lines() {
        let _ = writeln!(text, "  {}", printable(line));
    }
    for place in &finding.places {
        let _ = writeln!(text, "at {}", printable(&at(place)));
        for line in place.quoted.iter().flat_map(|quoted| quoted.lines()) {
            let _ = writeln!(text, "  | {}", printable(line));
        }
    }
    if let Some(issue) = finding.issue {
        let _ = writeln!(text, "issue: {}", issue_name(store, issue)?);
    }
    let reviewers = finding.reviewers.join(", ");
    for (name, value) in [
        ("severity", finding.severity.map(Severity::as_str)),
        ("class", finding.class.as_deref()),
        ("suggested fix", finding.suggestion.as_deref()),
        ("commit", finding.commit.as_deref()),
        (
            "raised by",
            (!reviewers.is_empty()).then_some(reviewers.as_str()),
        ),
        ("added by", Some(held.added_by.as_str())),
        ("settled by", held.settled_by.as_deref()),
    ] {
        if let Some(value) = value {
            let _ = writeln!(text, "{name}: {}", printable(value));
        }
    }
    Ok(Output::new(
        text,
        json!({ "finding": view_json(store, held)? }),
    ))
}

fn view_json(store: &Store, held: &FindingView) -> Result<Value, CliError> {
    let finding = &held.finding;
    let named = |issue: Option<Uuid>| -> Result<Value, CliError> {
        Ok(match issue {
            None => Value::Null,
            Some(id) => json!({ "id": id, "key": store.issue(id)?.and_then(|view| view.key) }),
        })
    };
    let (reason, fixed_in, deferred_to) = match &held.state {
        State::Rebutted { reason } | State::Accepted { reason } => (Some(reason), None, None),
        State::Fixed { commit } => (None, commit.as_ref(), None),
        State::Deferred { issue } => (None, None, Some(*issue)),
        State::Open => (None, None, None),
    };
    Ok(json!({
        "id": held.id,
        "text": finding.text,
        "places": finding.places,
        "issue": named(finding.issue)?,
        "commit": finding.commit,
        "severity": finding.severity,
        "class": finding.class,
        "suggestion": finding.suggestion,
        "reviewers": finding.reviewers,
        "state": held.state.as_str(),
        "reason": reason,
        "fixed_in": fixed_in,
        "deferred_to": named(deferred_to)?,
        "added_by": held.added_by,
        "added_for": held.added_for,
        "added_ms": held.added_ms,
        "settled_by": held.settled_by,
        "settled_ms": held.settled_ms,
    }))
}

/// An Issue's Findings for `tm show`: the open ones, and how many are settled
/// each way.
pub(crate) fn section(
    store: &Store,
    findings: &[FindingView],
    text: &mut String,
) -> Result<Value, CliError> {
    if !findings.is_empty() {
        let counts: Vec<String> = (State::NAMES.iter())
            .filter_map(|name| {
                let count = (findings.iter())
                    .filter(|held| held.state.as_str() == *name)
                    .count();
                (count > 0).then(|| format!("{count} {name}"))
            })
            .collect();
        let _ = writeln!(text, "Findings ({}):", counts.join(", "));
        for held in findings.iter().filter(|held| held.state == State::Open) {
            let _ = write!(text, "  {}", line(store, held)?);
        }
    }
    let views = findings.iter().map(|held| view_json(store, held));
    Ok(Value::Array(views.collect::<Result<_, _>>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_a_path_and_the_lines_after_its_last_colon() {
        let read = |given: &str| at(&place(given).unwrap());
        for same in ["src/a.rs", "src/a.rs:12", "src/a.rs:12-15", "a:b.rs"] {
            assert_eq!(read(same), same);
        }
        assert_eq!(read("./src/a.rs:12-12"), "src/a.rs:12");
        assert_eq!(read("src/a.rs:12:"), "src/a.rs:12");
        for column in ["src/a.rs:3:5", "src/a.rs:3:5-9", "src/a.rs:3:5:"] {
            assert_eq!(
                place(column).unwrap_err(),
                "names a column too; give src/a.rs:3"
            );
        }
        for typo in ["12-", "12,15", "12..15", "12-15-18", "99999999999"] {
            let refused = place(&format!("src/a.rs:{typo}")).unwrap_err();
            assert!(refused.contains("is not a line or a range"), "{refused}");
        }
        assert_eq!(read("v:1/a.rs"), "v:1/a.rs");
        assert!(place("../a.rs").is_err());
        assert!(place("/a.rs").is_err());
    }

    #[test]
    fn a_path_covers_the_files_under_it_and_not_its_namesakes() {
        let finding = Finding {
            text: "x".into(),
            places: vec![place("docs/a.md").unwrap(), place("src/a.rs:3").unwrap()],
            issue: None,
            commit: None,
            severity: None,
            class: None,
            suggestion: None,
            reviewers: Vec::new(),
        };
        for path in ["src", "src/a.rs", "docs"] {
            assert!(touches(&finding, path), "{path}");
        }
        for path in ["src/a", "sr", "a.rs"] {
            assert!(!touches(&finding, path), "{path}");
        }
    }
}
