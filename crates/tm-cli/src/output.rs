//! What a command prints: text for people, one JSON document for programs
//! (ADR 0011).

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::AsFd as _;
use std::process::ExitCode;
use std::sync::Mutex;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::CliError;

pub(crate) const SCHEMA_VERSION: u32 = 1;

/// Warnings found before the command ran, such as `TM_LOG`'s, which the
/// first JSON document carries; text mode prints them when they are found.
static STARTUP_WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps `warnings` for the first JSON document this run prints.
pub(crate) fn warn_in_json(warnings: Vec<String>) {
    if let Ok(mut held) = STARTUP_WARNINGS.lock() {
        held.extend(warnings);
    }
}

/// The startup warnings, once: a stream's later documents carry none.
fn startup_warnings() -> Vec<String> {
    STARTUP_WARNINGS
        .lock()
        .map_or_default(|mut held| std::mem::take(&mut *held))
}

/// A command's result, in both forms.
pub(crate) struct Output {
    pub(crate) text: String,
    pub(crate) data: Value,
    /// `data` already written as JSON; when set, `finish` prints it and
    /// ignores `data`.
    pub(crate) serialized: Option<String>,
    pub(crate) warnings: Vec<String>,
    /// It exits 1 all the same: a report of something to put right.
    pub(crate) unhealthy: bool,
}

impl Output {
    pub(crate) fn new(text: String, data: Value) -> Self {
        Self {
            text,
            data,
            serialized: None,
            warnings: Vec::new(),
            unhealthy: false,
        }
    }

    /// JSON output written straight from its parts: building a value of a
    /// list's thousands of rows only to write it costs as much as reading
    /// them.
    pub(crate) fn serialized(data: String) -> Self {
        Self {
            serialized: Some(data),
            ..Self::new(String::new(), Value::Null)
        }
    }

    /// A write's result: `batch` in the data and, with `hint`, a last line
    /// saying how to undo it (ADR 0012).
    pub(crate) fn batched(mut self, batch: Uuid, hint: bool) -> Self {
        self.data["batch"] = json!(batch);
        if hint {
            let _ = writeln!(self.text, "{}", undo_hint(batch));
        }
        self
    }
}

pub(crate) fn undo_hint(batch: Uuid) -> String {
    format!("undo this with: tm undo {}", short(batch))
}

/// An id's last 12 hex digits: a `UUIDv7` begins with its time, so only the
/// end tells ids made close together apart.
pub(crate) fn short(id: Uuid) -> String {
    let hex = id.simple().to_string();
    hex[hex.len() - 12..].to_owned()
}

/// Fewer hex digits would too often match more than one id.
const MIN_PART: usize = 8;

/// The one id among those `find` returns for `part`, a start or end of at
/// least [`MIN_PART`] hex digits, dashes ignored. `kind` names what the id is
/// (`batch`), and `within` where `find` looked (`written on this Replica`).
pub(crate) fn id_by_part(
    part: &str,
    (kind, within): (&str, &str),
    find: impl FnOnce(&str) -> Result<Vec<Uuid>, CliError>,
) -> Result<Uuid, CliError> {
    let digits = part.replace('-', "");
    let refuse = |message: String| CliError::new("invalid_value", message).with("field", kind);
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(refuse(format!(
            "{part:?} is not a {kind} id, which is hex digits"
        )));
    }
    if digits.len() < MIN_PART {
        return Err(refuse(format!(
            "{part:?} is too short to name a {kind}; give at least {MIN_PART} characters"
        )));
    }
    match find(&digits.to_ascii_lowercase())?.as_slice() {
        [] => Err(CliError::new(
            "not_found",
            format!("no {kind} {within} starts or ends with {part}"),
        )
        .with("kind", kind)
        .with("reference", part)),
        [only] => Ok(*only),
        several => Err(refuse(format!(
            "{part} matches more than one {kind}; give more of it, or its last characters"
        ))
        .with(
            "matches",
            several.iter().map(Uuid::to_string).collect::<Vec<_>>(),
        )),
    }
}

/// Whether `id` starts or ends with `digits`, lowercase hex.
pub(crate) fn id_has_part(id: Uuid, digits: &str) -> bool {
    let hex = id.simple().to_string();
    hex.starts_with(digits) || hex.ends_with(digits)
}

pub(crate) use tm_core::text::printable;

/// A span such as `2d 3h`, `1h 12m`, `2h` or `12m`, to the nearest minute.
pub(crate) fn span(ms: i64) -> String {
    let minutes = ms.clamp(0, i64::MAX - 30_000).saturating_add(30_000) / 60_000;
    let (days, hours, minutes) = (minutes / 1_440, minutes / 60 % 24, minutes % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "under a minute".to_owned(),
        (0, 0, _) => format!("{minutes}m"),
        (0, _, 0) => format!("{hours}h"),
        (0, _, _) => format!("{hours}h {minutes}m"),
        (_, 0, _) => format!("{days}d"),
        _ => format!("{days}d {hours}h"),
    }
}

/// When `snooze` ends, as in "snoozed until …".
pub(crate) fn snooze_end(snooze: tm_core::snooze::Snooze) -> String {
    match snooze {
        tm_core::snooze::Snooze::Until(until_ms) => format!("until {}", local_time(until_ms)),
        tm_core::snooze::Snooze::Activity => "until its next activity".into(),
    }
}

/// What `gate` waits for, as in "a Gate until …".
pub(crate) fn gate_wait(gate: &tm_core::gate::Gate) -> String {
    match gate {
        tm_core::gate::Gate::Timer { until_ms } => format!("until {}", local_time(*until_ms)),
        tm_core::gate::Gate::Human { of } => format!("on {of}'s answer"),
    }
}

/// An instant in this machine's time zone, to the minute.
pub(crate) fn local_time(utc_ms: i64) -> String {
    jiff::Timestamp::from_millisecond(utc_ms).map_or_else(
        |_| utc_ms.to_string(),
        |at| {
            at.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M %Z")
                .to_string()
        },
    )
}

/// This machine's UTC offset at an instant, in minutes.
pub(crate) fn local_offset_min(utc_ms: i64) -> Option<i64> {
    let at = jiff::Timestamp::from_millisecond(utc_ms).ok()?;
    let offset = jiff::tz::TimeZone::system().to_offset(at);
    Some(i64::from(offset.seconds()) / 60)
}

/// An instant at a recorded UTC offset, to the minute, such as
/// `2026-10-22 19:49 +05:30`; an offset that is not a real one prints UTC.
pub(crate) fn time_at(utc_ms: i64, offset_min: i64) -> String {
    let offset = i32::try_from(offset_min * 60)
        .ok()
        .and_then(|seconds| jiff::tz::Offset::from_seconds(seconds).ok())
        .unwrap_or(jiff::tz::Offset::UTC);
    jiff::Timestamp::from_millisecond(utc_ms).map_or_else(
        |_| utc_ms.to_string(),
        |at| {
            at.to_zoned_datetime(jiff::tz::TimeZone::fixed(offset))
                .strftime("%Y-%m-%d %H:%M %:z")
                .to_string()
        },
    )
}

/// Whether to print JSON, decided before the arguments are parsed so a
/// usage error is a document too. A `--json` after `--` is an argument, not
/// the flag.
pub(crate) fn json_mode(args: &[String], env: Option<&str>) -> bool {
    env == Some("1")
        || args
            .iter()
            .skip(1)
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--json")
}

/// In JSON mode a panic still ends in one document on stdout, and exits 1
/// rather than aborting.
pub(crate) fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "tm panicked".to_owned());
        let err = CliError::new("internal", message)
            .with("cause", "panic")
            .with("location", info.location().map(ToString::to_string));
        let _ = write(&format!("{}\n", err.document(&startup_warnings())));
        std::process::exit(1);
    }));
}

/// Prints the result and returns the exit code: 0 on success, 1 on failure or
/// for an unhealthy report.
pub(crate) fn finish(
    json: bool,
    result: Result<Output, CliError>,
    warnings: &[String],
) -> ExitCode {
    let (text, code) = match rendered(json, result, warnings) {
        Ok(rendered) => rendered,
        Err(code) => return code,
    };
    match write(&text) {
        Ok(()) => code,
        Err(err) => {
            if !json {
                eprintln!("tm: cannot write output: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

/// As [`finish`] for a command that prints again, text after `before`:
/// `None` once the reader has closed the pipe, so it stops.
pub(crate) fn finish_again(
    json: bool,
    result: Result<Output, CliError>,
    before: &str,
    warnings: &[String],
) -> Option<ExitCode> {
    let (text, code) = match rendered(json, result, warnings) {
        Ok((text, code)) if json => (text, code),
        Ok((text, code)) => (format!("{before}{text}"), code),
        Err(code) => return Some(code),
    };
    match stdout().and_then(|mut stdout| stdout.write_all(text.as_bytes())) {
        Ok(()) => Some(code),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => None,
        Err(err) => {
            if !json {
                eprintln!("tm: cannot write output: {err}");
            }
            Some(ExitCode::FAILURE)
        }
    }
}

/// The text to print and its exit code, or the code alone once a text
/// error has gone to stderr.
fn rendered(
    json: bool,
    result: Result<Output, CliError>,
    warnings: &[String],
) -> Result<(String, ExitCode), ExitCode> {
    let mut joined = if json { startup_warnings() } else { Vec::new() };
    let warnings = if joined.is_empty() {
        warnings
    } else {
        joined.extend_from_slice(warnings);
        &joined[..]
    };
    let code = match &result {
        Ok(output) if output.unhealthy => ExitCode::FAILURE,
        Ok(_) => ExitCode::SUCCESS,
        Err(err) => err.exit_code(),
    };
    Ok(match (json, result) {
        // The keys in the order a JSON value sorts them, so the bytes match.
        (
            true,
            Ok(Output {
                serialized: Some(data),
                warnings: own,
                ..
            }),
        ) => (
            format!(
                "{{\"data\":{data},\"schema_version\":{SCHEMA_VERSION},\"warnings\":{}}}\n",
                json!(warnings.iter().chain(&own).collect::<Vec<_>>())
            ),
            code,
        ),
        (true, Ok(output)) => (
            format!(
                "{}\n",
                json!({
                    "schema_version": SCHEMA_VERSION,
                    "data": output.data,
                    "warnings": warnings.iter().chain(&output.warnings).collect::<Vec<_>>(),
                })
            ),
            code,
        ),
        (true, Err(err)) => (format!("{}\n", err.document(warnings)), code),
        (false, Ok(output)) => {
            for warning in warnings.iter().chain(&output.warnings) {
                eprintln!("tm: warning: {warning}");
            }
            (output.text, code)
        }
        (false, Err(err)) => {
            for warning in warnings.iter().chain(&err.warnings) {
                eprintln!("tm: warning: {warning}");
            }
            eprintln!("tm: {}", err.message);
            if let Some(fix) = &err.fix {
                eprintln!("  fix: {fix}");
            }
            return Err(err.exit_code());
        }
    })
}

/// A reader that stops early, as `head` does, is not an error, but a full
/// disk is, and so is a stdout not open for writing. Writes go through a copy
/// of the descriptor: std's stdout drops such a write and reports success.
fn write(text: &str) -> io::Result<()> {
    quiet_on_broken_pipe(stdout().and_then(|mut stdout| stdout.write_all(text.as_bytes())))
}

/// Stdout as a file: unlike `io::stdout()`, it reports a descriptor that
/// cannot be written instead of swallowing the error.
pub(crate) fn stdout() -> io::Result<File> {
    io::stdout().as_fd().try_clone_to_owned().map(File::from)
}

/// A reader that closed the pipe, as `head` does, has had what it wanted.
pub(crate) fn quiet_on_broken_pipe(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        std::iter::once("tm")
            .chain(list.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_span_reads_in_its_two_largest_units() {
        for (ms, shown) in [
            (-5, "under a minute"),
            (29_999, "under a minute"),
            (30_000, "1m"),
            (3_569_999, "59m"),
            (7_199_000, "2h"),
            (4_320_000, "1h 12m"),
            (86_369_999, "23h 59m"),
            (86_399_999, "1d"),
            (86_460_000, "1d"),
            (183_600_000, "2d 3h"),
        ] {
            assert_eq!(span(ms), shown, "{ms}");
        }
    }

    #[test]
    fn json_mode_comes_from_the_flag_before_double_dash_or_the_environment() {
        assert!(json_mode(&args(&["show", "--json", "X-1"]), None));
        assert!(json_mode(&args(&["--json", "show"]), None));
        assert!(!json_mode(&args(&["comment", "X-1", "--", "--json"]), None));
        assert!(json_mode(&args(&["show"]), Some("1")));
        assert!(!json_mode(&args(&["show"]), Some("0")));
        assert!(!json_mode(&args(&["show", "--jsonx"]), None));
    }
}
