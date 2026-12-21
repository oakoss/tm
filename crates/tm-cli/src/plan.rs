//! `tm plan`: a snapshot of a plan file on an Issue, kept with its history.

use std::fmt::Write as _;
use std::io::{self, IsTerminal as _};

use serde_json::{Value, json};
use tm_core::scheme::PLAN;
use tm_store::{Draft, IssueView, WriteOptions};

use crate::error::CliError;
use crate::fields;
use crate::here::{self, Here};
use crate::output::{Output, printable};

#[derive(clap::Args, Clone)]
pub(crate) struct Plan {
    /// The Issue's Key or full id.
    issue: String,
    /// Record this file's contents as the plan, or `-` to read stdin.
    #[arg(long, value_name = "FILE")]
    from: Option<String>,
    /// Write past another Agent session's live Claim; only once that session
    /// has stopped work on the Issue.
    #[arg(long, requires = "from")]
    force: bool,
}

pub(crate) fn run(args: &Plan) -> Result<Output, CliError> {
    match &args.from {
        None => show(&here::read()?, &args.issue),
        Some(from) => here::write(|here| record(here, &args.issue, from, args.force)),
    }
}

fn show(here: &Here, reference: &str) -> Result<Output, CliError> {
    let (view, _) = issue(here, reference)?;
    let name = view.shown_key();
    let plan = view.fields.get(PLAN).and_then(Value::as_str);
    let text = match plan {
        // A pipe gets the snapshot as recorded, so `tm plan KEY > plan.md` round-trips.
        Some(plan) if !io::stdout().is_terminal() => plan.to_owned(),
        Some(plan) => plan.lines().fold(String::new(), |mut text, line| {
            let _ = writeln!(text, "{}", printable(line));
            text
        }),
        None if carried(here, &view) => {
            format!("{name} has no plan; record one with tm plan {name} --from FILE\n")
        }
        None => format!("{name} has no plan, and its Scheme gives its type no plan field\n"),
    };
    let data = json!({ "issue": { "id": view.id, "key": view.key }, "plan": plan });
    Ok(Output::new(text, data))
}

fn record(
    here: &mut Here,
    reference: &str,
    from: &str,
    force: bool,
) -> Result<(Output, Vec<String>), CliError> {
    let (view, version) = issue(here, reference)?;
    let name = view.shown_key();
    if !carried(here, &view) {
        let kind = view.issue_type().unwrap_or("its type");
        return Err(CliError::new(
            "invalid_value",
            format!("{name} is a {kind}, which its Scheme gives no plan field"),
        )
        .with("field", PLAN));
    }
    let identity = here.writer()?;
    let forced = |err| CliError::past_claim(err, "tm plan --force");
    // Before the file is read, so a refusal keeps piped text.
    (here.store)
        .check_protected(&identity.actor, view.id, &[PLAN], force)
        .map_err(forced)?;
    let text = read(from)?;
    let before = view.fields.get(PLAN).and_then(Value::as_str);
    let data = |batch: Value| {
        json!({
            "issue": { "id": view.id, "key": view.key },
            "batch": batch,
            "lines": text.lines().count(),
            "previous_lines": before.map(|plan| plan.lines().count()),
        })
    };
    if before == Some(text.as_str()) {
        // Unchanged only if no write landed while the file was read.
        here.store.check_version(view.id, version, &[PLAN])?;
        let output = Output::new(format!("{name}: nothing changed\n"), data(Value::Null));
        return Ok((output, identity.warnings));
    }
    let draft = Draft {
        actor: identity.actor.clone(),
        project: view.project,
        subject: view.id,
        change: fields::set(PLAN, json!(text)),
    };
    let options = WriteOptions {
        force,
        based_on: Some(version),
        ..WriteOptions::default()
    };
    let written = here.store.write(vec![draft], &options).map_err(forced)?;
    let op = here.passing(written).remove(0);
    let was = before.map_or_else(|| "none".to_owned(), |plan| lines(plan.lines().count()));
    let said = format!(
        "recorded the plan on {name}: {} (was {was})\n",
        lines(text.lines().count())
    );
    let output = here.undoable(
        Output::new(said, data(json!(op.op_id))),
        op.op_id,
        &identity.actor,
    )?;
    Ok((output, identity.warnings))
}

/// The Issue `reference` names and the version it was read at.
fn issue(here: &Here, reference: &str) -> Result<(IssueView, i64), CliError> {
    let id = here.issue(reference)?;
    here.store.issue_with_version(id)?.ok_or_else(|| {
        CliError::new("not_found", format!("no Issue is {reference}"))
            .with("kind", "issue")
            .with("reference", reference)
    })
}

/// Whether the Issue's type carries the plan field in its Scheme.
fn carried(here: &Here, view: &IssueView) -> bool {
    let scheme = here.store.schemes().of(view.project);
    (scheme.field(PLAN)).is_some_and(|field| {
        view.issue_type()
            .is_none_or(|issue_type| scheme.carries(issue_type, field))
    })
}

/// The plan as `from` holds it, `-` being stdin; refused when blank.
fn read(from: &str) -> Result<String, CliError> {
    let text = if from == "-" {
        fields::read_stdin_text(PLAN)?
    } else {
        let failed =
            |reason: String| CliError::new("io", format!("{from}: {reason}")).with("path", from);
        // A FIFO with no writer, or a device such as /dev/zero, would never end.
        let metadata = std::fs::metadata(from).map_err(|err| failed(err.to_string()))?;
        if !metadata.is_file() {
            return Err(failed(
                "is not a regular file; pipe it in with --from -".to_owned(),
            ));
        }
        std::fs::read_to_string(from).map_err(|err| {
            failed(if err.kind() == io::ErrorKind::InvalidData {
                "is not UTF-8".to_owned()
            } else {
                err.to_string()
            })
        })?
    };
    if text.trim().is_empty() {
        let source = if from == "-" { "stdin" } else { from };
        return Err(
            CliError::new("invalid_value", format!("the plan in {source} is blank"))
                .with("field", PLAN)
                .with("reason", "is blank"),
        );
    }
    Ok(text)
}

fn lines(count: usize) -> String {
    if count == 1 {
        "1 line".to_owned()
    } else {
        format!("{count} lines")
    }
}
