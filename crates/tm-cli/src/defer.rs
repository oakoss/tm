//! `tm defer`: snooze an Issue, or end its snooze.

use serde_json::json;
use tm_core::snooze::{FIELD, Snooze};

use crate::error::CliError;
use crate::here::{self, Here};
use crate::output::{Output, snooze_end};
use crate::when::until_ms;

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("end").required(true))]
pub(crate) struct Defer {
    /// The Issue's Key or full id.
    issue: String,
    /// Snooze it until this time: a duration from now such as `3d`, a date
    /// `YYYY-MM-DD` (its start, in local time), or an RFC 3339 time.
    #[arg(long, value_name = "WHEN", group = "end")]
    until: Option<String>,
    /// Snooze it until its next comment or change, whoever makes it.
    #[arg(long, group = "end")]
    until_activity: bool,
    /// End its snooze now.
    #[arg(long, group = "end")]
    clear: bool,
}

pub(crate) fn run(args: &Defer) -> Result<Output, CliError> {
    here::write(|here| write(here, args))
}

fn write(here: &mut Here, args: &Defer) -> Result<(Output, Vec<String>), CliError> {
    let id = here.issue(&args.issue)?;
    let snooze = match &args.until {
        Some(when) => Some(Snooze::Until(until_ms(when, here.store.utc_ms()?)?)),
        None => args.until_activity.then_some(Snooze::Activity),
    };
    let identity = here.writer()?;
    let written = here.store.snooze(&identity.actor, id, snooze)?;
    let ops = here.passing(written);
    let view = here.store.issue(id)?;
    let key = view.as_ref().and_then(|view| view.key.as_deref());
    let shown = tm_store::shown_key(key, id);
    let text = match (snooze, ops.is_empty()) {
        (Some(snooze), _) => format!("{shown} is snoozed {}\n", snooze_end(snooze)),
        (None, false) => format!("{shown} is no longer snoozed\n"),
        (None, true) => format!("{shown}: nothing changed\n"),
    };
    let mut data = json!({
        "issue": { "id": id, "key": key },
        (FIELD): snooze.map(|snooze| snooze.to_string()),
    });
    let output = if let Some(op) = ops.first() {
        here.undoable(Output::new(text, data), op.op_id, &identity.actor)?
    } else {
        data["batch"] = serde_json::Value::Null;
        Output::new(text, data)
    };
    Ok((output, identity.warnings))
}
