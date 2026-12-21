//! `tm gate`: hold an Issue back until a time, or lift a Gate (ADR 0023).

use serde_json::json;
use tm_core::Change;
use tm_core::gate::Gate;
use tm_store::{Draft, GateView, WriteOptions};
use uuid::Uuid;

use crate::error::CliError;
use crate::here::{self, Here};
use crate::output::{Output, gate_wait, id_by_part, id_has_part, short};

#[derive(clap::Args, Clone)]
pub(crate) struct GateArgs {
    /// The Issue's Key or full id.
    issue: String,
    /// Hold it back until this time: a duration from now such as `3d`, a
    /// date `YYYY-MM-DD` (its start, in local time), or an RFC 3339 time.
    #[arg(long, value_name = "WHEN", required_unless_present = "lift")]
    until: Option<String>,
    /// Lift the Gate with this id.
    #[arg(long, value_name = "ID", conflicts_with = "until")]
    lift: Option<String>,
}

pub(crate) fn run(args: &GateArgs) -> Result<Output, CliError> {
    here::write(|here| write(here, args))
}

fn write(here: &mut Here, args: &GateArgs) -> Result<(Output, Vec<String>), CliError> {
    let id = here.issue(&args.issue)?;
    let project = (here.store.issue(id)?)
        .map(|view| view.project)
        .ok_or_else(|| CliError::new("not_found", format!("no Issue is {}", args.issue)))?;
    let gates = here.store.gates(id)?;
    let change = match (&args.until, &args.lift) {
        (_, Some(which)) => {
            let gate = pick(&gates, &args.issue, which)?;
            // Only tm answer and tm withdraw settle a question.
            if (gates.iter()).any(|held| held.id == gate && matches!(held.gate, Gate::Human { .. }))
            {
                return Err(CliError::new(
                    "invalid_value",
                    format!(
                        "Gate {} waits on a question; tm answer or tm withdraw settles it",
                        short(gate)
                    ),
                )
                .with("field", "lift"));
            }
            Change::LiftGate { gate, lifted: true }
        }
        (Some(when), None) => Change::AddGate {
            gate: Gate::Timer {
                until_ms: until_ms(when, here.store.utc_ms()?)?,
            },
        },
        (None, None) => unreachable!("clap requires --until or --lift"),
    };
    let lifted = match &change {
        Change::LiftGate { gate, .. } => Some(*gate),
        _ => None,
    };
    let identity = here.writer()?;
    let draft = Draft {
        actor: identity.actor.clone(),
        project,
        subject: id,
        change,
    };
    let written = here.store.write(vec![draft], &WriteOptions::default())?;
    let op = here.passing(written).remove(0);
    let gate = lifted.unwrap_or(op.op_id);
    let key = here.store.issue(id)?.and_then(|view| view.key);
    let shown = tm_store::shown_key(key.as_deref(), id);
    let before = gates;
    let gates = here.store.gates(id)?;
    // `gates` leaves a lifted Gate out, so its view comes from `before`.
    let lifted_view = (before.iter().find(|held| held.id == gate)).map(|held| GateView {
        holds: false,
        ..held.clone()
    });
    let view = match lifted {
        Some(_) => lifted_view.as_ref(),
        None => gates.iter().find(|held| held.id == gate),
    };
    let text = match (lifted, view) {
        (Some(_), _) => format!("lifted Gate {} on {shown}\n", short(gate)),
        (None, Some(view)) => format!(
            "{shown} waits {} (Gate {})\n",
            gate_wait(&view.gate),
            short(gate)
        ),
        (None, None) => format!("added Gate {} on {shown}\n", short(gate)),
    };
    let data = json!({
        "issue": { "id": id, "key": key },
        // `gates` leaves out a lifted Gate.
        "gate": view,
        "gates": gates,
    });
    Ok((
        here.undoable(Output::new(text, data), op.op_id, &identity.actor)?,
        identity.warnings,
    ))
}

/// `when` as UTC milliseconds: a duration from `now_ms`, a date's start in
/// local time, or an RFC 3339 time. One already past is refused, since it
/// would hold nothing back.
fn until_ms(when: &str, now_ms: i64) -> Result<i64, CliError> {
    let refused = |reason: &str| {
        CliError::new("invalid_value", format!("--until {when:?} {reason}"))
            .with("field", "until")
            .with("reason", reason)
    };
    let at = if let Some(ms) = tm_core::duration::parse_ms(when) {
        i64::try_from(ms)
            .ok()
            .and_then(|ms| now_ms.checked_add(ms))
            .ok_or_else(|| refused("is too far ahead"))?
    } else if tm_core::scheme::is_date(when) {
        let date: jiff::civil::Date = when.parse().map_err(|_| refused("is no date"))?;
        date.at(0, 0, 0, 0)
            .to_zoned_datetime(
                jiff::tz::TimeZone::try_system()
                    .map_err(|_| refused("needs a readable local time zone; set TZ"))?,
            )
            .map_err(|_| refused("has no start in the local time zone"))?
            .timestamp()
            .as_millisecond()
    } else {
        when.parse::<jiff::Timestamp>()
            .map_err(|_| {
                refused("is not a duration such as 3d, a date YYYY-MM-DD or an RFC 3339 time")
            })?
            .as_millisecond()
    };
    if at <= now_ms {
        return Err(refused("is already past"));
    }
    Ok(at)
}

/// The Gate `which` names among `gates`: a unique start or end of its id, as
/// `tm show` prints its end.
fn pick(gates: &[GateView], reference: &str, which: &str) -> Result<Uuid, CliError> {
    let within = format!("on {reference}");
    id_by_part(which, ("Gate", &within), |digits| {
        let ids = gates.iter().map(|gate| gate.id);
        Ok(ids.filter(|id| id_has_part(*id, digits)).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_reads_a_duration_a_date_and_a_time() {
        let now = jiff::Timestamp::from_second(1_800_000_000)
            .unwrap()
            .as_millisecond();
        assert_eq!(until_ms("2h", now).unwrap(), now + 7_200_000);
        assert_eq!(
            until_ms("2027-01-15T12:00:00Z", now).unwrap(),
            "2027-01-15T12:00:00Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_millisecond()
        );
        assert!(until_ms("2027-02-01", now).is_ok());
        for bad in ["0m", "2020-01-01", "soon"] {
            assert!(until_ms(bad, now).is_err(), "{bad}");
        }
    }
}
