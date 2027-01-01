//! Who tm asks, and how: only a person at a terminal (ADR 0014), on stderr,
//! with what is shown on stdout.

use std::io::{self, BufRead, IsTerminal, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::identity;
use crate::output::printable;

/// Set while `tm tui` draws on the terminal, where a question would print
/// into its screen, and under `--json`.
static HELD: AtomicBool = AtomicBool::new(false);

/// No one is asked for the rest of this process.
pub(crate) fn hold() {
    HELD.store(true, Ordering::Relaxed);
}

/// Reads a line for a question; `None` at end of input.
pub(crate) trait Prompt: FnMut(&str) -> Result<Option<String>, String> {}
impl<F: FnMut(&str) -> Result<Option<String>, String>> Prompt for F {}

/// A person at a terminal, the only one tm asks: stdin and stdout are
/// terminals and no Agent is detected.
pub(crate) fn human() -> bool {
    !HELD.load(Ordering::Relaxed)
        && is_human(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            identity::agent_detected(identity::env),
        )
}

fn is_human(terminal: bool, agent: bool) -> bool {
    terminal && !agent
}

/// Writes `text` as [`readable`], through a copy of the descriptor, as
/// `output::finish` does: std's stdout reports success for a write to one that
/// takes none, and a caller shows `text` to gate a write on it being seen.
pub(crate) fn print_now(text: &str) -> Result<(), String> {
    io::stdout()
        .flush()
        .and_then(|()| crate::output::stdout())
        .and_then(|mut out| out.write_all(readable(text).as_bytes()))
        .map_err(|err| format!("cannot write output: {err}"))
}

/// `text` with each line printable, so that what a file holds, an unchanged
/// line of its diff included, cannot hide or redraw what a person says yes to.
fn readable(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| match line.strip_suffix('\n') {
            Some(line) => printable(line) + "\n",
            None => printable(line),
        })
        .collect()
}

/// Shows `shown` and asks `question` at the terminal, defaulting to no.
pub(crate) fn ask(shown: &str, question: &str) -> Result<bool, String> {
    print_now(shown)?;
    eprint!("{question} [y/N] ");
    answer(&mut io::stdin().lock())
}

/// A yes read from `input`; anything else, end of input included, is no.
fn answer(input: &mut impl BufRead) -> Result<bool, String> {
    let mut line = Vec::new();
    let read = input
        .read_until(b'\n', &mut line)
        .map_err(|err| format!("cannot read the answer: {err}"))?;
    if read == 0 {
        eprintln!();
    }
    Ok(matches!(line.trim_ascii(), b"y" | b"Y" | b"yes"))
}

/// Asks `question` at the terminal for a line of text.
pub(crate) fn prompt(question: &str) -> Result<Option<String>, String> {
    eprint!("{question}");
    line(&mut io::stdin().lock())
}

/// One line read from `input`, trimmed, or `None` at end of input.
fn line(input: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut line = String::new();
    let read = input
        .read_line(&mut line)
        .map_err(|err| format!("cannot read the answer: {err}"))?;
    if read == 0 {
        eprintln!();
        return Ok(None);
    }
    Ok(Some(line.trim().to_owned()))
}

pub(crate) fn stopped() -> String {
    "stopped at the prompt; nothing written".into()
}

/// Answers to a `missing_fields` refusal, as `FIELD=VALUE`.
pub(crate) type Answers = Vec<(String, String)>;

/// What asks for a `missing_fields` refusal's values; tests answer in place
/// of a person.
pub(crate) type Asker<'a> =
    dyn FnMut(&crate::error::CliError) -> Result<Option<Answers>, crate::error::CliError> + 'a;

/// An [`Asker`] that asks for each field at most once: an answer that landed
/// and still left the refusal would otherwise be asked for forever.
pub(crate) struct Asking<'a> {
    ask: &'a mut Asker<'a>,
    answered: Vec<String>,
}

impl<'a> Asking<'a> {
    pub(crate) fn new(ask: &'a mut Asker<'a>) -> Self {
        Self {
            ask,
            answered: Vec::new(),
        }
    }

    /// `err`'s values, or `None` when nobody answers or `err` names a field
    /// answered before.
    pub(crate) fn anew(
        &mut self,
        err: &crate::error::CliError,
    ) -> Result<Option<Answers>, crate::error::CliError> {
        let again: Vec<&str> = (err
            .details
            .get("fields")
            .and_then(serde_json::Value::as_array))
        .into_iter()
        .flatten()
        .filter_map(|field| field["name"].as_str())
        .filter(|name| self.answered.iter().any(|done| done == name))
        .collect();
        if !again.is_empty() {
            eprintln!(
                "tm: {} was answered and still lacks a value",
                again.join(", ")
            );
            return Ok(None);
        }
        let given = (self.ask)(err)?;
        if let Some(given) = &given {
            self.answered
                .extend(given.iter().map(|(field, _)| field.clone()));
        }
        Ok(given)
    }
}

/// [`missing_values`] for any field.
pub(crate) fn at_terminal(
    err: &crate::error::CliError,
) -> Result<Option<Vec<(String, String)>>, crate::error::CliError> {
    missing_values(err, |_| true)
}

/// For a person at a terminal, a value for each field a `missing_fields`
/// refusal names, as `FIELD=VALUE`; `None` when nobody is asked, the
/// refusal is another, `can_give` refuses a field, or a field is left blank.
pub(crate) fn missing_values(
    err: &crate::error::CliError,
    can_give: impl Fn(&str) -> bool,
) -> Result<Option<Vec<(String, String)>>, crate::error::CliError> {
    if !human() {
        return Ok(None);
    }
    missing_values_from(err, can_give, prompt)
}

fn missing_values_from(
    err: &crate::error::CliError,
    can_give: impl Fn(&str) -> bool,
    mut ask: impl Prompt,
) -> Result<Option<Vec<(String, String)>>, crate::error::CliError> {
    let Some(fields) = (err.code == "missing_fields")
        .then(|| err.details.get("fields"))
        .flatten()
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(None);
    };
    let named: Vec<(&str, Vec<&str>)> = fields
        .iter()
        .filter_map(|field| {
            let name = field["name"].as_str()?;
            let allowed = (field["allowed"].as_array().into_iter().flatten())
                .filter_map(serde_json::Value::as_str)
                .collect();
            Some((name, allowed))
        })
        .collect();
    if named.is_empty() || !named.iter().all(|(name, _)| can_give(name)) {
        return Ok(None);
    }
    // The refusal's advice after "; " is what this asking does.
    let short = err.message.split("; ").next().unwrap_or_default();
    eprintln!("{}; a blank answer stops", crate::output::printable(short));
    let mut given = Vec::new();
    for (name, allowed) in named {
        let choices = if allowed.is_empty() {
            String::new()
        } else {
            format!(" (one of: {})", allowed.join(", "))
        };
        loop {
            let answer = ask(&format!("{name}{choices}: "))
                .map_err(|message| crate::error::CliError::new("io", message))?;
            let Some(value) = answer.filter(|value| !value.is_empty()) else {
                return Ok(None);
            };
            // Refused as a flag's value would be, so a placeholder is never stored.
            if let Err(why) = crate::fields::not_placeholder(&value) {
                eprintln!("tm: {why}");
            } else if !allowed.is_empty() && !allowed.contains(&value.as_str()) {
                eprintln!("tm: {name} is one of: {}", allowed.join(", "));
            } else {
                given.push((name.to_owned(), value));
                break;
            }
        }
    }
    Ok(Some(given))
}

#[cfg(test)]
mod tests {
    use super::{Asking, answer, is_human, line, missing_values_from, readable};

    #[test]
    fn what_is_shown_before_a_yes_cannot_redraw_itself() {
        let diff = " kept \u{1b}[8m\n-mine\r\u{1b}[2K-old\n+a\u{202e}b\r\n\n+end";
        assert_eq!(
            readable(diff),
            " kept \\u{1b}[8m\n-mine\\r\\u{1b}[2K-old\n+a\\u{202e}b\\r\n\n+end"
        );
    }

    #[test]
    fn only_a_person_at_a_terminal_is_asked() {
        assert!(is_human(true, false));
        assert!(!is_human(false, false), "a pipe is never asked");
        assert!(!is_human(true, true), "an Agent is never asked");
    }

    #[test]
    fn only_a_yes_is_yes() {
        for (typed, yes) in [
            ("y\n", true),
            ("yes\n", true),
            (" Y \n", true),
            ("\n", false),
            ("no\n", false),
            ("yess\n", false),
            ("", false),
        ] {
            assert_eq!(answer(&mut typed.as_bytes()), Ok(yes), "{typed:?}");
        }
    }

    fn short_of(fields: serde_json::Value) -> crate::error::CliError {
        crate::error::CliError::new("missing_fields", "TM-1 cannot enter todo without area")
            .with("fields", fields)
    }

    #[test]
    fn each_missing_field_is_asked_with_its_choices_until_one_is_left_blank() {
        let err = short_of(serde_json::json!([
            { "name": "area" },
            { "name": "size", "allowed": ["s", "m"] },
        ]));
        let mut asked = Vec::new();
        let mut typed = ["3", "m"].into_iter();
        let given = missing_values_from(
            &err,
            |_| true,
            |question: &str| {
                asked.push(question.to_owned());
                Ok(typed.next().map(str::to_owned))
            },
        );
        assert_eq!(
            given.unwrap(),
            Some(vec![
                ("area".into(), "3".into()),
                ("size".into(), "m".into())
            ])
        );
        assert_eq!(asked, ["area: ", "size (one of: s, m): "]);

        for answer in [Some(String::new()), None] {
            let blank = missing_values_from(&err, |_| true, |_: &str| Ok(answer.clone()));
            assert_eq!(blank.unwrap(), None, "{answer:?}");
        }
    }

    #[test]
    fn nothing_is_asked_for_another_refusal_or_a_field_that_cannot_be_given() {
        let never = |_: &str| -> Result<Option<String>, String> { panic!("asked") };
        let other = crate::error::CliError::new("invalid_value", "no");
        assert_eq!(missing_values_from(&other, |_| true, never).unwrap(), None);
        let err = short_of(serde_json::json!([{ "name": "parent" }]));
        assert_eq!(missing_values_from(&err, |_| false, never).unwrap(), None);
    }

    #[test]
    fn a_placeholder_answer_is_refused_and_asked_again() {
        let err = short_of(serde_json::json!([{ "name": "title" }]));
        let mut typed = ["<title>", "made"].into_iter();
        let given = missing_values_from(
            &err,
            |_| true,
            |_: &str| Ok(typed.next().map(str::to_owned)),
        );
        assert_eq!(given.unwrap(), Some(vec![("title".into(), "made".into())]));
    }

    #[test]
    fn a_refusal_naming_any_field_answered_before_is_not_asked() {
        let mut asked = 0;
        let mut ask = |_: &crate::error::CliError| {
            asked += 1;
            Ok(Some(vec![("tags".into(), "x".into())]))
        };
        let mut asking = Asking::new(&mut ask);
        let tags = short_of(serde_json::json!([{ "name": "tags" }]));
        assert!(asking.anew(&tags).unwrap().is_some());
        let area = short_of(serde_json::json!([{ "name": "area" }]));
        assert!(asking.anew(&area).unwrap().is_some());
        let both = short_of(serde_json::json!([{ "name": "area" }, { "name": "tags" }]));
        assert_eq!(asking.anew(&both).unwrap(), None);
        drop(asking);
        assert_eq!(asked, 2);
    }

    #[test]
    fn an_answer_not_among_the_allowed_values_is_asked_again() {
        let err = short_of(serde_json::json!([{ "name": "priority", "allowed": ["high", "low"] }]));
        let mut typed = ["none", "high"].into_iter();
        let given = missing_values_from(
            &err,
            |_| true,
            |_: &str| Ok(typed.next().map(str::to_owned)),
        );
        assert_eq!(
            given.unwrap(),
            Some(vec![("priority".into(), "high".into())])
        );
    }

    #[test]
    fn a_line_is_trimmed_and_end_of_input_is_none() {
        assert_eq!(line(&mut " ops \n".as_bytes()), Ok(Some("ops".into())));
        assert_eq!(line(&mut "\n".as_bytes()), Ok(Some(String::new())));
        assert_eq!(line(&mut "".as_bytes()), Ok(None));
    }
}
