//! `tm finding` and `tm findings`: what reviews said about the code, and how
//! each point was settled (ADR 0024).

use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::ProjectId;
use tm_core::finding::{Finding, Lines, MAX_QUOTED_LINES, Place, Severity, State};
use tm_store::{FindingView, NewIssue, Store, StoreError};
use uuid::Uuid;

use crate::error::CliError;
use crate::fields;
use crate::here::{self, Here};
use crate::identity::Identity;
use crate::output::{Output, id_by_part, id_has_part, printable, short};

/// How much of a Finding a line shows, in bytes: its first place, and its text
/// and how it was settled.
#[derive(Clone, Copy)]
pub(crate) struct Width {
    place: usize,
    text: usize,
}

const LISTED: Width = Width {
    place: usize::MAX,
    text: 100,
};

/// `tm prime` shares one budget among its sections.
const PRIMED: Width = Width {
    place: 40,
    text: 48,
};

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

/// The Findings of every Project this repo maps, or only the open ones: a
/// Finding's path is from the repository's root, whichever directory a Project
/// has.
pub(crate) fn of_repo(here: &Here, only_open: bool) -> Result<Vec<FindingView>, StoreError> {
    here.store.findings_in(&mapped(here)?, only_open)
}

/// Why a search by path finds nothing, when the Workspace holds no Project
/// this repo maps.
pub(crate) fn unmapped(here: &Here) -> Result<Option<String>, StoreError> {
    if !mapped(here)?.is_empty() {
        return Ok(None);
    }
    Ok(here.project().err().map(|err| err.message))
}

/// The Projects this repo maps.
pub(crate) fn mapped(here: &Here) -> Result<Vec<ProjectId>, StoreError> {
    let mapped = here.repo_projects()?;
    Ok(mapped.into_iter().map(|(id, _)| id).collect())
}

/// The Finding `which` names among those of every Project this repo maps, as
/// `tm show` prints them wherever it runs.
fn pick(here: &Here, which: &str) -> Result<FindingView, CliError> {
    let findings = of_repo(here, false)?;
    let id = id_by_part(which, ("Finding", "in this repo's Projects"), |digits| {
        let ids = findings.iter().map(|finding| finding.id);
        Ok(ids.filter(|id| id_has_part(*id, digits)).collect())
    })?;
    (findings.into_iter().find(|finding| finding.id == id))
        .ok_or_else(|| CliError::new("not_found", format!("no Finding is {which}")))
}

pub(crate) fn run(command: FindingCommand) -> Result<Output, CliError> {
    if let FindingCommand::Show { id } = &command {
        return reading(|here| {
            let finding = pick(here, id)?;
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
    let (id, state) = match command {
        FindingCommand::Add(args) => return add(here, args, by),
        FindingCommand::Defer(args) => return defer(here, &args, by),
        FindingCommand::Fix { id, commit } => (id, State::Fixed { commit }),
        FindingCommand::Rebut { id, reason } => (id, State::Rebutted { reason }),
        FindingCommand::Accept { id, reason } => (id, State::Accepted { reason }),
        FindingCommand::Reopen { id } => (id, State::Open),
        FindingCommand::Show { .. } => unreachable!("show writes nothing"),
    };
    let held = pick(here, &id)?;
    settle(here, &held, state, by)
}

fn settle(
    here: &mut Here,
    held: &FindingView,
    state: State,
    by: &Identity,
) -> Result<Output, CliError> {
    let ops = here.store.settle_finding(&by.actor, held.id, state)?;
    let finding = pick(here, &held.id.to_string())?;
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

fn add(here: &mut Here, args: Add, by: &Identity) -> Result<Output, CliError> {
    let project = here.project()?;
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
    let given = finding.clone();
    let added = (here.store).add_finding(&by.actor, project, finding, State::Open)?;
    let finding = pick(here, &added.finding.to_string())?;
    let name = short(finding.id);
    let on = match finding.finding.issue {
        Some(issue) => format!(" on {}", issue_name(&here.store, issue)?),
        None => String::new(),
    };
    let not_kept = not_kept(&here.store, &given, &finding.finding)?;
    let mut text = match (&added.held, added.ops.is_empty()) {
        (None, _) => format!("added Finding {name}\n"),
        (Some(_), false) => format!("Finding {name}{on} is open again\n"),
        (Some(state), true) => format!(
            "Finding {name}{on} already says that, and is {}\n",
            state_line(&here.store, state)?
        ),
    };
    if !not_kept.is_empty() {
        let said: Vec<String> = not_kept.iter().map(|(_, said)| printable(said)).collect();
        let said = said.join(", ");
        let _ = writeln!(text, "  not kept, as only its state can change: {said}");
    }
    let mut fields: Vec<&str> = not_kept.iter().map(|(field, _)| *field).collect();
    fields.dedup();
    let data = json!({
        "finding": view_json(&here.store, &finding)?,
        "created": added.held.is_none(),
        "not_kept": fields,
    });
    match added.ops.first() {
        Some(op) => here.undoable(Output::new(text, data), op.op_id, &by.actor),
        None => Ok(Output::new(text, data)),
    }
}

/// What `given` says that the same Finding, `held`, does not: each field's
/// name in JSON, and how to say it. A place without lines loses nothing to a
/// held one in its file.
fn not_kept(
    store: &Store,
    given: &Finding,
    held: &Finding,
) -> Result<Vec<(&'static str, String)>, CliError> {
    let mut lost = Vec::new();
    for place in &given.places {
        let same = |other: &&Place| {
            other.path == place.path && (place.lines.is_none() || other.lines == place.lines)
        };
        let mut same = held.places.iter().filter(same).peekable();
        if same.peek().is_none() {
            lost.push(("places", format!("place {}", at(place))));
        } else if place.quoted.is_some() && !same.any(|other| other.quoted == place.quoted) {
            lost.push(("places", format!("the text of {}", at(place))));
        }
    }
    if let Some(issue) = given.issue.filter(|_| given.issue != held.issue) {
        lost.push(("issue", format!("Issue {}", issue_name(store, issue)?)));
    }
    if let Some(commit) = &given.commit {
        let held = held.commit.as_deref();
        if !held.is_some_and(|held| same_commit(held, commit)) {
            lost.push(("commit", format!("commit {commit}")));
        }
    }
    if let Some(class) = given.class.as_ref().filter(|_| given.class != held.class) {
        lost.push(("class", format!("class {class}")));
    }
    if let Some(severity) = given.severity.filter(|_| given.severity != held.severity) {
        lost.push(("severity", format!("severity {}", severity.as_str())));
    }
    if given.suggestion.is_some() && given.suggestion != held.suggestion {
        lost.push(("suggestion", "the suggested fix".into()));
    }
    for reviewer in &given.reviewers {
        if !held.reviewers.contains(reviewer) {
            lost.push(("reviewers", format!("reviewer {reviewer}")));
        }
    }
    let mut said = HashSet::new();
    lost.retain(|(_, what)| said.insert(what.clone()));
    Ok(lost)
}

/// Whether `a` and `b` name one commit: the same text, or a hash and its short
/// form, which git gives at least 7 digits by default.
fn same_commit(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let hash = |text: &str| text.len() >= 7 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    a == b || (hash(short) && hash(long) && long.starts_with(short))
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

fn defer(here: &mut Here, args: &Defer, by: &Identity) -> Result<Output, CliError> {
    let held = pick(here, &args.id)?;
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
    let finding = pick(here, &held.id.to_string())?;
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
    let issue = (args.issue.as_deref())
        .map(|reference| here.issue(reference))
        .transpose()?;
    let path = args.path.as_deref().map(path_given).transpose()?;
    let words: Vec<String> = args.words.iter().map(|word| word.to_lowercase()).collect();
    // An Issue's own, whichever Project it is in, as `tm show` counts them.
    let all = match issue {
        Some(issue) => here.store.issue_findings(issue)?,
        // As tm list --path and tm prime count a file's.
        None if path.is_some() => of_repo(here, false)?,
        None => here.store.findings(here.project()?)?,
    };
    let held = all.len();
    let found: Vec<FindingView> = all
        .into_iter()
        .filter(|held| args.state == "all" || held.state.as_str() == args.state)
        .filter(|held| args.severity.is_none() || held.finding.severity == args.severity)
        .filter(|held| (path.as_deref()).is_none_or(|path| touches(&held.finding, path)))
        .filter(|held| {
            let text = searched(held).to_lowercase();
            words.iter().all(|word| text.contains(word.as_str()))
        })
        .collect();
    let mut text = String::new();
    for finding in &found {
        text.push_str(&line(&here.store, finding, LISTED)?);
    }
    if found.is_empty() {
        text = match held {
            0 if issue.is_some() => "no Findings on that Issue\n".to_owned(),
            0 if path.is_some() => "no Findings in this repo's Projects\n".to_owned(),
            0 => "no Findings in this Project\n".to_owned(),
            n if args.state == "all" => format!("no Findings match, of {n}\n"),
            n => format!("no Findings match, of {n}; --state all includes the settled ones\n"),
        };
    }
    let views: Vec<Value> = (found.iter())
        .map(|finding| view_json(&here.store, finding))
        .collect::<Result<_, _>>()?;
    let data = json!({ "findings": views, "total": found.len(), "held": held });
    let mut output = Output::new(text, data);
    if path.is_some() {
        output.warnings.extend(unmapped(here)?);
    }
    Ok(output)
}

/// Whether `finding` is in the file `path`, or in one under it.
pub(crate) fn touches(finding: &Finding, path: &str) -> bool {
    finding.places.iter().any(|place| within(&place.path, path))
}

/// Whether `file` is `path`, or lies under it.
pub(crate) fn within(file: &str, path: &str) -> bool {
    (file.strip_prefix(path)).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `given` as a path from the repository root.
pub(crate) fn path_given(given: &str) -> Result<String, CliError> {
    tm_core::paths::normalize(given).map_err(|reason| {
        CliError::new("invalid_value", format!("the path {reason}"))
            .with("field", "path")
            .with("reason", reason)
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

/// `3acd1d51e3fe  high  src/a.rs:12  reads the file twice  (TM-7, accepted: on
/// purpose)`, the text and how it was settled each cut to `width`.
pub(crate) fn line(store: &Store, held: &FindingView, width: Width) -> Result<String, CliError> {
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
        notes.push(crate::list::cut(
            &state_line(store, &held.state)?,
            width.text,
        ));
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!("  ({})", notes.join(", "))
    };
    Ok(format!(
        "{}  {severity}  {}{more}  {}{notes}\n",
        short(held.id),
        cut_start(&printable(&place), width.place),
        crate::list::cut(&printable(first), width.text)
    ))
}

/// `text` cut to `bytes` from its start, as a path's end tells the most.
fn cut_start(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    let room = bytes.saturating_sub('…'.len_utf8());
    let mut starts = text.char_indices().map(|(at, _)| at);
    let start = starts.find(|at| text.len() - at <= room);
    format!("…{}", &text[start.unwrap_or(text.len())..])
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
        "settled_for": held.settled_for,
        "settled_ms": held.settled_ms,
    }))
}

/// `findings` as JSON lists them.
pub(crate) fn all_json(store: &Store, findings: &[FindingView]) -> Result<Value, CliError> {
    let views = findings.iter().map(|held| view_json(store, held));
    Ok(Value::Array(views.collect::<Result<_, _>>()?))
}

/// An Issue's Findings: those on it, and those deferred to it.
pub(crate) struct OfIssue {
    on: Vec<FindingView>,
    carried: Vec<FindingView>,
}

pub(crate) fn of_issue(store: &Store, issue: Uuid) -> Result<OfIssue, StoreError> {
    Ok(OfIssue {
        on: store.issue_findings(issue)?,
        carried: store.carried_findings(issue)?,
    })
}

/// What `tm show` says of the Findings of the Issue `name`.
pub(crate) fn sections(
    store: &Store,
    name: &str,
    found: &OfIssue,
    (data, text): (&mut Value, &mut String),
) -> Result<(), CliError> {
    data["findings"] = section(store, name, &found.on, text)?;
    data["carried_findings"] = carried_section(store, &found.carried, text)?;
    Ok(())
}

/// The Findings deferred to the Issue `tm show` prints, so whoever picks it up
/// sees them.
fn carried_section(
    store: &Store,
    findings: &[FindingView],
    text: &mut String,
) -> Result<Value, CliError> {
    if !findings.is_empty() {
        let _ = writeln!(text, "Findings deferred here ({}):", findings.len());
        for held in findings {
            let _ = write!(text, "  {}", line(store, held, LISTED)?);
        }
    }
    all_json(store, findings)
}

/// The Findings of the Issue `name` for `tm show`: the open ones, and how many
/// are settled each way, with the command that lists those.
fn section(
    store: &Store,
    name: &str,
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
            let _ = write!(text, "  {}", line(store, held, LISTED)?);
        }
        if findings.iter().any(|held| held.state != State::Open) {
            let _ = writeln!(
                text,
                "  the settled: tm findings --issue {name} --state all"
            );
        }
    }
    all_json(store, findings)
}

/// The Findings `tm prime` shows; the rest are counted.
const PRIME_SHOWN: usize = 5;

/// `Open Findings on your changes`, the newest few of `findings`.
pub(crate) fn prime_section(
    store: &Store,
    findings: &[FindingView],
    text: &mut String,
) -> Result<Value, CliError> {
    let shown = &findings[..findings.len().min(PRIME_SHOWN)];
    if !shown.is_empty() {
        let _ = writeln!(text, "Open Findings on your changes ({}):", findings.len());
        for held in shown {
            let _ = write!(text, "  {}", line(store, held, PRIMED)?);
        }
        if findings.len() > shown.len() {
            let more = findings.len() - shown.len();
            let _ = writeln!(text, "  and {more} more: tm findings --path FILE");
        }
    }
    Ok(json!({ "findings": all_json(store, shown)?, "total": findings.len() }))
}

/// The Findings on `path`: the open ones, or with `all` the settled ones too.
pub(crate) fn on_path(here: &Here, path: &str, all: bool) -> Result<Vec<FindingView>, CliError> {
    let mut findings = of_repo(here, !all)?;
    findings.retain(|held| touches(&held.finding, path));
    Ok(findings)
}

/// `Findings on PATH`, below the Issues `tm list --path` lists.
pub(crate) fn path_section(
    store: &Store,
    path: &str,
    findings: &[FindingView],
    text: &mut String,
) -> Result<(), CliError> {
    if !findings.is_empty() {
        let _ = writeln!(
            text,
            "Findings on {} ({}):",
            printable(path),
            findings.len()
        );
        for held in findings {
            let _ = write!(text, "  {}", line(store, held, LISTED)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_hash_is_the_same_commit_by_its_short_form() {
        for (a, b) in [("HEAD", "HEAD"), ("75b8993", "75b8993aaaa0")] {
            assert!(same_commit(a, b) && same_commit(b, a), "{a} and {b}");
        }
        for (a, b) in [
            ("HEAD", "HEAD~1"),
            ("v1.2", "v1.2.1"),
            ("release-1", "release-10"),
            ("75b8993", "7"),
            ("75b8993", "75b8994aaaa0"),
        ] {
            assert!(!same_commit(a, b) && !same_commit(b, a), "{a} and {b}");
        }
    }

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
