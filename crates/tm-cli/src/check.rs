//! `tm check`: an Issue's Checks, ticked by hand.

use serde_json::json;
use tm_core::Change;
use tm_core::op::CHECKS_FIELD;
use tm_store::{CheckView, Draft, WriteOptions};
use uuid::Uuid;

use crate::error::CliError;
use crate::fields;
use crate::here::{self, Here};
use crate::output::{Output, id_by_part, id_has_part, short};

#[derive(clap::Args, Clone)]
pub(crate) struct Check {
    /// The Issue's Key or full id.
    issue: String,
    /// The new Check's text, or `-` to read it from stdin.
    #[arg(required_unless_present_any = ["tick", "untick", "remove"])]
    text: Option<String>,
    /// Give the Check with this id the text instead.
    #[arg(long, value_name = "ID", requires = "text", conflicts_with_all = ["tick", "untick", "remove"])]
    edit: Option<String>,
    /// Tick the Check with this id.
    #[arg(long, value_name = "ID", conflicts_with_all = ["text", "untick", "remove"])]
    tick: Option<String>,
    /// Untick the Check with this id.
    #[arg(long, value_name = "ID", conflicts_with_all = ["text", "tick", "remove"])]
    untick: Option<String>,
    /// Remove the Check with this id.
    #[arg(long, value_name = "ID", conflicts_with_all = ["text", "tick", "untick"])]
    remove: Option<String>,
    /// Change Checks another Agent session's live Claim protects; only once
    /// that session has stopped work on the Issue.
    #[arg(long)]
    force: bool,
}

enum Action {
    /// A new Check's text, or with an id an edit of that Check's.
    Text(Option<String>, String),
    Tick(String, bool),
    Remove(String),
}

pub(crate) fn run(args: Check) -> Result<Output, CliError> {
    let action = match (args.text, args.tick, args.untick, args.remove) {
        (_, Some(id), _, _) => Action::Tick(id, true),
        (_, _, Some(id), _) => Action::Tick(id, false),
        (_, _, _, Some(id)) => Action::Remove(id),
        (text, ..) => Action::Text(args.edit, text.unwrap_or_default()),
    };
    here::write(|here| write(here, (&args.issue, args.force), action))
}

fn write(
    here: &mut Here,
    (reference, force): (&str, bool),
    action: Action,
) -> Result<(Output, Vec<String>), CliError> {
    let id = here.issue(reference)?;
    let project = (here.store.issue(id)?)
        .map(|view| view.project)
        .ok_or_else(|| CliError::new("not_found", format!("no Issue is {reference}")))?;
    let identity = here.writer()?;
    let forced = |err| CliError::past_claim(err, "tm check --force");
    let checks = here.store.checks(id)?;
    let (change, verb) = match action {
        Action::Text(which, text) => {
            let edited = (which.map(|which| pick(&checks, reference, &which))).transpose()?;
            // Before piped text is read, so a refusal keeps it.
            (here.store)
                .check_protected(&identity.actor, id, &[CHECKS_FIELD], force)
                .map_err(forced)?;
            let text = given(text)?;
            match edited {
                None => (Change::AddCheck { text }, "added"),
                Some(check)
                    if checks
                        .iter()
                        .any(|held| held.id == check && held.text == text) =>
                {
                    return Ok((unchanged(here, id, check, &checks)?, identity.warnings));
                }
                Some(check) => (Change::EditCheck { check, text }, "edited"),
            }
        }
        Action::Tick(which, done) => {
            let check = pick(&checks, reference, &which)?;
            if checks
                .iter()
                .any(|held| held.id == check && held.done == done)
            {
                return Ok((unchanged(here, id, check, &checks)?, identity.warnings));
            }
            let verb = if done { "ticked" } else { "unticked" };
            (Change::TickCheck { check, done }, verb)
        }
        Action::Remove(which) => {
            let check = pick(&checks, reference, &which)?;
            (
                Change::RemoveCheck {
                    check,
                    removed: true,
                },
                "removed",
            )
        }
    };
    let check = match &change {
        Change::TickCheck { check, .. }
        | Change::EditCheck { check, .. }
        | Change::RemoveCheck { check, .. } => Some(*check),
        _ => None,
    };
    let draft = Draft {
        actor: identity.actor.clone(),
        project,
        subject: id,
        change,
    };
    let options = WriteOptions {
        force,
        ..WriteOptions::default()
    };
    let written = here.store.write(vec![draft], &options).map_err(forced)?;
    let op = here.passing(written).remove(0);
    let check = check.unwrap_or(op.op_id);
    let key = here.store.issue(id)?.and_then(|view| view.key);
    let shown = tm_store::shown_key(key.as_deref(), id);
    let before = checks;
    let checks = here.store.checks(id)?;
    let done = checks.iter().filter(|check| check.done).count();
    let text = format!(
        "{verb} Check {} on {shown} ({done} of {} done)\n",
        short(check),
        checks.len()
    );
    let data = json!({
        "issue": { "id": id, "key": key },
        // `checks` leaves out a removed Check.
        "check": checks.iter().chain(&before).find(|held| held.id == check),
        "checks": checks,
    });
    Ok((
        here.undoable(Output::new(text, data), op.op_id, &identity.actor)?,
        identity.warnings,
    ))
}

/// A Check's text as given, `-` read from stdin, trimmed and not blank.
fn given(text: String) -> Result<String, CliError> {
    let stdin = text == "-";
    let text = if stdin {
        fields::read_stdin_text("text")?
    } else {
        text
    };
    let text = text.trim().to_owned();
    if text.is_empty() && stdin {
        return Err(fields::refused("text", "is blank"));
    }
    if text.is_empty() {
        return Err(CliError::new("invalid_value", "a Check cannot be blank")
            .with("field", "text")
            .with("reason", "is blank"));
    }
    Ok(text)
}

/// The answer to a change that leaves Check `check` as it is, which writes
/// nothing.
fn unchanged(here: &Here, id: Uuid, check: Uuid, checks: &[CheckView]) -> Result<Output, CliError> {
    let key = here.store.issue(id)?.and_then(|view| view.key);
    let shown = tm_store::shown_key(key.as_deref(), id);
    let data = json!({
        "issue": { "id": id, "key": key },
        "batch": null,
        "check": checks.iter().find(|held| held.id == check),
        "checks": checks,
    });
    Ok(Output::new(format!("{shown}: nothing changed\n"), data))
}

/// The Check `which` names among `checks`: a unique start or end of its id,
/// as `tm show` prints its end.
fn pick(checks: &[CheckView], reference: &str, which: &str) -> Result<Uuid, CliError> {
    let within = format!("on {reference}");
    id_by_part(which, ("Check", &within), |digits| {
        let ids = checks.iter().map(|check| check.id);
        Ok(ids.filter(|id| id_has_part(*id, digits)).collect())
    })
}
