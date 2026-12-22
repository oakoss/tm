//! `tm fix`: mends the Issues that break their Scheme, a Violation at a time
//! for a person at a terminal, or by moving every Issue out of a Status its
//! Workflow no longer has. Each fix is the edit or move that makes it, so
//! Claims, parents and undo behave as they do there.

use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::Scheme;
use tm_core::violation::Violation;
use tm_store::IssueView;

use crate::edit::{self, Edit};
use crate::error::CliError;
use crate::fields::{self, quoted};
use crate::here::{self, Here};
use crate::moves::{self, Move};
use crate::output::{Output, printable};
use crate::prompt::{self, Prompt};
use crate::{doctor, list};

#[derive(clap::Args)]
pub(crate) struct Fix {
    /// Move every Issue in Status FROM, which its Workflow no longer has, to
    /// TO, such as old=todo; repeat for more.
    #[arg(long, value_name = "FROM=TO", value_parser = fields::split_pair)]
    status: Vec<(String, String)>,
}

pub(crate) fn run(args: &Fix) -> Result<Output, CliError> {
    if !args.status.is_empty() {
        fields::given_once(args.status.iter().map(|(from, _)| from))?;
        return here::write(|here| map(here, &args.status));
    }
    if prompt::human() {
        return here::write(|here| walk(here, prompt::prompt));
    }
    let here = here::read()?;
    match listed(&here) {
        Ok(mut output) => {
            let own = std::mem::take(&mut output.warnings);
            output.warnings = here.warnings.into_iter().chain(own).collect();
            Ok(output)
        }
        Err(err) => Err(err.warned(here.warnings)),
    }
}

/// The Issues that break their Scheme among those `tm doctor` checks, oldest
/// first, with its all-clear and its line for the Issues it left out.
struct Broken {
    issues: Vec<IssueView>,
    fits: String,
    unchecked: Option<String>,
}

/// Refuses, as `tm doctor` reports, when no Issue can be checked: a store
/// fault as itself, a repo that maps no Project as `not_checked`.
fn broken(here: &Here) -> Result<Broken, CliError> {
    let read = doctor::scoped(here).map_err(|why| match why {
        doctor::Unchecked::Store(err) => CliError::from(err),
        unmapped @ doctor::Unchecked::Unmapped => CliError::new(
            "not_checked",
            format!(
                "Issues are not checked against their Scheme {}",
                unmapped.reason()
            ),
        ),
    })?;
    let (fits, unchecked) = (doctor::fits(&read), doctor::unchecked_line(&read));
    let mut issues = read.issues;
    issues.retain(|issue| !issue.violations.is_empty());
    Ok(Broken {
        issues,
        fits,
        unchecked,
    })
}

fn status_of(view: &IssueView) -> &str {
    view.fields
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[derive(Default)]
struct Mapped {
    text: String,
    moved: Vec<Value>,
    failed: Vec<Value>,
    warnings: Vec<String>,
}

/// Moves each Issue whose Status its Workflow lacks by `mapping`, each its
/// own batch, and goes on past any it cannot move, since a busy store can
/// free up. Any not moved fails the command, carrying every row.
fn map(here: &mut Here, mapping: &[(String, String)]) -> Result<(Output, Vec<String>), CliError> {
    // A mapping matches each Issue by the Status it had when the run began.
    // An all-clear never prints here: no Issue to move says nothing moved.
    let Broken {
        issues,
        fits: _,
        unchecked,
    } = broken(here)?;
    let lost: Vec<(uuid::Uuid, String, String)> = (issues.iter())
        .filter(|view| view.violations.contains(&Violation::StatusOutsideWorkflow))
        .map(|view| (view.id, view.shown_key(), status_of(view).to_owned()))
        .collect();
    let mut report = Mapped {
        warnings: unchecked.into_iter().collect(),
        ..Mapped::default()
    };
    let mut used = vec![false; mapping.len()];
    for (id, key, from) in &lost {
        let Some(at) = mapping.iter().position(|(given, _)| given == from) else {
            continue;
        };
        used[at] = true;
        map_one(here, (*id, key, from), &mapping[at].1, &mut report);
    }
    let Mapped {
        mut text,
        moved,
        failed,
        mut warnings,
    } = report;
    for ((from, _), used) in mapping.iter().zip(used) {
        if !used {
            warnings.push(format!(
                "no Issue is in {}, or its Workflow still has it, so nothing moved from it",
                printable(from)
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    warnings.retain(|warning| seen.insert(warning.clone()));
    if !failed.is_empty() {
        let message = format!(
            "moved {}, {} not moved; the warnings say why",
            moved.len(),
            failed.len()
        );
        // An error prints no stdout, so what landed, parents started
        // included, goes out with the warnings.
        let landed = text
            .lines()
            .filter(|line| !line.starts_with("undo this with"));
        let warnings = landed.map(str::to_owned).chain(warnings).collect();
        return Err(CliError::new("not_moved", message)
            .with("moved", moved)
            .with("failed", failed)
            .warned(warnings));
    }
    if moved.is_empty() {
        text.push_str("nothing to move\n");
    }
    let data = json!({ "moved": moved, "failed": failed });
    Ok((Output::new(text, data), warnings))
}

/// Moves the Issue `id`, which was in `from` when the run began, to `to`,
/// reading it again first: an earlier move can have started it as a parent.
fn map_one(
    here: &mut Here,
    (id, key, from): (uuid::Uuid, &str, &str),
    to: &str,
    report: &mut Mapped,
) {
    let now = here
        .store
        .issue(id)
        .map(|view| view.map(|view| status_of(&view).to_owned()));
    let written = match now {
        Ok(Some(now)) if now != from => {
            let (from, now) = (printable(from), printable(&now));
            let left = format!("{key} left {from} before its turn; it is in {now}");
            report.warnings.push(left);
            return;
        }
        Ok(None) => {
            report
                .warnings
                .push(format!("{key} is gone, so it was not moved"));
            return;
        }
        Ok(Some(_)) => moves::write(here, &Move::to(key, to, None)),
        Err(err) => Err(err.into()),
    };
    match written {
        Ok((output, identity)) => {
            report.text.push_str(&output.text);
            (report.warnings).extend(output.warnings.into_iter().chain(identity));
            // The move landed, so a failed read names the Status asked for.
            let after = here.store.issue(id).ok().flatten();
            let to = after.as_ref().map_or(to, status_of);
            (report.moved).push(json!({ "issue": key, "from": from, "to": to }));
        }
        Err(err) => {
            let mut warning = format!("{key} was not moved: {}", err.message);
            // A busy store's message already ends in its fix, retry.
            let fix = err
                .fix
                .as_ref()
                .filter(|fix| !err.message.ends_with(fix.as_str()));
            if let Some(fix) = fix {
                let _ = write!(warning, "; {fix}");
            }
            report.warnings.push(printable(&warning));
            let mut row = json!({ "issue": key, "from": from, "error": err.code });
            if let Some(allowed) = err.details.get("allowed") {
                row["allowed"] = allowed.clone();
            }
            report.failed.push(row);
        }
    }
}

enum Mend {
    Edit(Edit),
    Move(Move),
}

/// Asks about each Violation of each broken Issue in turn, reading the Issue
/// again after every write, since a fix can mend or make others. A blank
/// answer skips one, a refused write asks again, and end of input stops.
fn walk(here: &mut Here, mut ask: impl Prompt) -> Result<(Output, Vec<String>), CliError> {
    let Broken {
        issues,
        fits,
        unchecked,
    } = broken(here)?;
    if issues.is_empty() {
        let text = format!("{fits}\n");
        return Ok((
            Output::new(text, json!({ "fixed": 0 })),
            unchecked.into_iter().collect(),
        ));
    }
    eprintln!("a blank answer skips a Violation; end of input stops");
    let mut tally = Walked {
        warnings: unchecked.into_iter().collect(),
        ..Walked::default()
    };
    for issue in issues {
        match walk_issue(here, issue.id, &mut ask, &mut tally) {
            Ok(true) => {}
            Ok(false) => break,
            // A read failed; what landed stays.
            Err(err) => {
                let mut warnings = tally.warnings;
                let fixed = tally.fixed;
                warnings.push(format!(
                    "fixed {fixed} before this; tm doctor lists what is left"
                ));
                return Err(err.warned(warnings));
            }
        }
    }
    let Walked {
        fixed,
        skipped,
        stopped,
        mut warnings,
    } = tally;
    let mut text = format!("fixed {fixed}");
    if stopped {
        text.push_str(", then stopped; tm doctor lists what is left");
    } else if skipped > 0 {
        let _ = write!(text, ", skipped {skipped}; tm doctor lists them");
    }
    text.push('\n');
    let mut seen = std::collections::HashSet::new();
    warnings.retain(|warning| seen.insert(warning.clone()));
    Ok((Output::new(text, json!({ "fixed": fixed })), warnings))
}

#[derive(Default)]
struct Walked {
    fixed: usize,
    skipped: usize,
    stopped: bool,
    warnings: Vec<String>,
}

/// Asks about each Violation of the Issue `id` until each is mended or
/// skipped; false once end of input stops the walk.
fn walk_issue(
    here: &mut Here,
    id: uuid::Uuid,
    ask: &mut impl Prompt,
    tally: &mut Walked,
) -> Result<bool, CliError> {
    let mut passed: Vec<Violation> = Vec::new();
    while let Some(view) = here.store.issue(id)? {
        let Some(violation) = view
            .violations
            .iter()
            .find(|violation| !tm_core::violation::had(&passed, violation))
            .cloned()
        else {
            break;
        };
        let scheme = here.store.schemes().of(view.project).clone();
        let Some(answer) =
            ask(&question(&scheme, &view, &violation)).map_err(|err| CliError::new("io", err))?
        else {
            tally.stopped = true;
            return Ok(false);
        };
        let Some(mend) = mend(&scheme, &view, &violation, &answer) else {
            passed.push(violation);
            continue;
        };
        let key = view.shown_key();
        let before = std::mem::discriminant(&remedy(&scheme, &view, &violation));
        let written = match &mend {
            Mend::Edit(edit) => edit::write(here, &key, edit),
            Mend::Move(to) => moves::write(here, to),
        };
        match written {
            Ok((output, identity)) => {
                tally.fixed += 1;
                (tally.warnings).extend(output.warnings.into_iter().chain(identity));
                prompt::print_now(&output.text).map_err(|err| CliError::new("io", err))?;
                // Fixed only once gone; a write that changed what it needs,
                // as a known type does, is asked again rather than skipped.
                let after = here.store.issue(id)?;
                if let Some(after) =
                    after.filter(|after| tm_core::violation::had(&after.violations, &violation))
                {
                    tally.fixed -= 1;
                    if std::mem::discriminant(&remedy(&scheme, &after, &violation)) == before {
                        eprintln!("tm: {key} still {}", list::broken(&violation));
                        passed.push(violation);
                    }
                }
            }
            // The refusal's fix is a command; here the answer is asked again,
            // which also retries a busy store.
            Err(err) => eprintln!("tm: {}", printable(&err.message)),
        }
    }
    tally.skipped += passed.len();
    Ok(true)
}

fn known_type<'a>(scheme: &Scheme, view: &'a IssueView) -> Option<&'a str> {
    view.issue_type()
        .filter(|issue_type| scheme.issue_type(issue_type).is_some())
}

enum Remedy<'a> {
    /// A move to one of these Statuses: a Status is never given by an edit.
    Move(Vec<String>),
    /// A type the Scheme knows, without which there is no Workflow to move in.
    Retype,
    Give(&'a str),
    Clear(&'a str),
}

fn remedy<'a>(scheme: &Scheme, view: &IssueView, violation: &'a Violation) -> Remedy<'a> {
    match violation {
        Violation::MissingField { field } if field != "status" => Remedy::Give(field),
        Violation::MissingForStatus { field, .. } | Violation::UnfilledTemplate { field, .. } => {
            Remedy::Give(field)
        }
        Violation::UncarriedField { field } => Remedy::Clear(field),
        Violation::MissingField { .. } | Violation::StatusOutsideWorkflow => {
            match known_type(scheme, view).and_then(|issue_type| scheme.workflow(issue_type)) {
                Some(workflow) => Remedy::Move(
                    workflow
                        .statuses
                        .iter()
                        .map(|status| status.id.clone())
                        .collect(),
                ),
                None => Remedy::Retype,
            }
        }
    }
}

/// The values `field` may take when the Scheme lists them.
fn allowed(scheme: &Scheme, field: &str) -> Vec<String> {
    fields::described(scheme, &[field.to_owned()])[0]["allowed"]
        .as_array()
        .map_or_default(|allowed| {
            allowed
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn choices(scheme: &Scheme, field: &str) -> String {
    let allowed = allowed(scheme, field);
    if allowed.is_empty() {
        String::new()
    } else {
        format!(" (one of: {})", allowed.join(", "))
    }
}

fn question(scheme: &Scheme, view: &IssueView, violation: &Violation) -> String {
    let key = view.shown_key();
    let issue_type = printable(view.issue_type().unwrap_or_default());
    match (remedy(scheme, view, violation), violation) {
        (Remedy::Move(statuses), Violation::StatusOutsideWorkflow) => format!(
            "{key} is in {}, which the {issue_type} Workflow does not have; move it to ({}): ",
            printable(status_of(view)),
            statuses.join(", ")
        ),
        (Remedy::Move(statuses), _) => {
            format!(
                "{key} has no Status; move it to ({}): ",
                statuses.join(", ")
            )
        }
        (Remedy::Retype, _) => format!(
            "{key}'s type {issue_type} is not in the Scheme; give it one of ({}): ",
            scheme.type_ids().join(", ")
        ),
        (Remedy::Give(field), Violation::MissingForStatus { status, .. }) => format!(
            "{key} is in {}, which requires {field}{}: ",
            printable(status),
            choices(scheme, field)
        ),
        (Remedy::Give(field), Violation::UnfilledTemplate { status, .. }) => format!(
            "{key} is in {}, which requires {field}, and it is still its type's Description template: ",
            printable(status),
        ),
        (Remedy::Give(field), _) => format!(
            "{key} has no {field}, which every Issue needs{}: ",
            choices(scheme, field)
        ),
        (Remedy::Clear(field), _) => {
            let held = match view.fields.get(field) {
                Some(value) => edit::shown(value),
                None => elements(view, field).join(", "),
            };
            format!(
                "{key}'s type {issue_type} does not carry {field}, which holds {}; clear it? [y/N] ",
                printable(&held)
            )
        }
    }
}

/// The write `answer` asks for, or `None` to skip the Violation.
fn mend(scheme: &Scheme, view: &IssueView, violation: &Violation, answer: &str) -> Option<Mend> {
    if answer.is_empty() {
        return None;
    }
    let key = view.shown_key();
    Some(match remedy(scheme, view, violation) {
        Remedy::Move(_) => Mend::Move(Move::to(&key, answer, None)),
        Remedy::Retype => Mend::Edit(Edit::field(&key, "type", Some(answer), None)),
        Remedy::Give(field) => {
            let multi = fields::is_multi(scheme, field);
            Mend::Edit(Edit::giving(&key, field, answer, multi))
        }
        Remedy::Clear(field) => {
            if !matches!(answer, "y" | "Y" | "yes") {
                return None;
            }
            let held = elements(view, field);
            if held.is_empty() {
                Mend::Edit(Edit::field(&key, field, None, None))
            } else {
                Mend::Edit(Edit::removing(&key, field, &held))
            }
        }
    })
}

/// The values a field of several values holds; `tm edit --unset` refuses
/// such a field, so it is cleared by removing each.
fn elements(view: &IssueView, field: &str) -> Vec<String> {
    view.sets
        .get(field)
        .map_or_default(|held| held.keys().cloned().collect())
}

/// Each Violation with the command that mends it, for whoever tm does not
/// ask: an Agent, a pipe, or `--json`.
fn listed(here: &Here) -> Result<Output, CliError> {
    let (mut text, mut rows) = (String::new(), Vec::new());
    let Broken {
        issues,
        fits,
        unchecked,
    } = broken(here)?;
    for view in issues {
        let scheme = here.store.schemes().of(view.project).clone();
        let key = view.shown_key();
        for violation in &view.violations {
            let (fix, allowed) = command(&scheme, &view, violation);
            let _ = writeln!(text, "{key}  {}: {fix}", list::broken(violation));
            let mut row = json!(violation);
            row["issue"] = json!(key);
            row["fix"] = json!(fix);
            if !allowed.is_empty() {
                row["allowed"] = json!(allowed);
            }
            rows.push(row);
        }
    }
    if rows.is_empty() {
        let _ = writeln!(text, "{fits}");
    }
    let mut output = Output::new(text, json!({ "violations": rows }));
    output.warnings.extend(unchecked);
    Ok(output)
}

/// The command that mends `violation`, and the values its placeholder may
/// take when the Scheme lists them.
fn command(scheme: &Scheme, view: &IssueView, violation: &Violation) -> (String, Vec<String>) {
    let key = quoted(&view.shown_key());
    match remedy(scheme, view, violation) {
        Remedy::Move(statuses) => (format!("tm move {key} {}", quoted("<status>")), statuses),
        Remedy::Retype => (
            format!("tm edit {key} --set {}", quoted("type=<type>")),
            scheme.type_ids(),
        ),
        Remedy::Give(field) => {
            // tm edit gives a type and a title by --set, not create's flags.
            let flag = match field {
                "type" | "title" => format!("--set {}", quoted(&format!("{field}=<value>"))),
                _ => {
                    let names = [field.to_owned()];
                    let unfilled = matches!(violation, Violation::UnfilledTemplate { .. });
                    fields::Lacking::with(scheme, &names, unfilled)
                        .placeholders()
                        .collect()
                }
            };
            (format!("tm edit {key} {flag}"), allowed(scheme, field))
        }
        Remedy::Clear(field) => {
            let held = elements(view, field);
            let flags: Vec<String> = if held.is_empty() {
                vec![format!("--unset {}", quoted(field))]
            } else {
                (held.iter())
                    .map(|elem| format!("--remove {}", quoted(&format!("{field}={elem}"))))
                    .collect()
            };
            (format!("tm edit {key} {}", flags.join(" ")), Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers each question with the next of `typed`, recording what was
    /// asked; `None` stands for end of input.
    fn scripted<'a>(typed: &'a [Option<&'a str>], asked: &'a mut Vec<String>) -> impl Prompt + 'a {
        let mut typed = typed.iter();
        move |question: &str| {
            asked.push(question.to_owned());
            Ok(typed.next().expect("asked too often").map(str::to_owned))
        }
    }

    fn scheme(at: &here::Place, statuses: &str, carried: &str) {
        scheme_file(
            at,
            &format!(
                "[fields.area]\ntype = \"number\"\n\n[fields.tag]\ntype = \"text\"\n\n[fields.paths]\ntype = \"file_paths\"\n\n[workflows.gated]\nstart = \"todo\"\nstatuses = [\n{statuses}]\n\n[types.chore]\nworkflow = \"gated\"\n{carried}"
            ),
        );
    }

    fn scheme_file(at: &here::Place, text: &str) {
        here::fixture_scheme(at, text);
    }

    /// TM-1 in a Status the Workflow then loses, TM-2 and TM-3 short of a
    /// field todo then requires, and TM-3 holding a field chore then stops
    /// carrying.
    fn broken_three() -> Here {
        let at = here::fixture();
        let todo = "  { id = \"todo\", category = \"todo\" },\n";
        let done = "  { id = \"done\", category = \"done\" },\n";
        scheme(
            &at,
            &format!("{todo}  {{ id = \"old\", category = \"todo\" }},\n{done}"),
            "",
        );
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (tm_core::Actor::human("jace"), here.project().unwrap());
        for title in ["a", "b", "c"] {
            here.store
                .create_issue(&jace, project, "chore", title)
                .unwrap();
        }
        moves::write(&mut here, &Move::to("TM-1", "old", None)).unwrap();
        edit::write(
            &mut here,
            "TM-3",
            &Edit::field("TM-3", "tag", Some("x"), None),
        )
        .unwrap();
        let gated = "  { id = \"todo\", category = \"todo\", requires = [\"area\"] },\n";
        scheme(&at, &format!("{gated}{done}"), "fields = [\"area\"]\n");
        here::open_at(&at).unwrap()
    }

    #[test]
    fn a_walk_asks_each_violation_again_until_mended_or_skipped() {
        let mut here = broken_three();
        let typed = [Some("todo"), Some("done"), Some(""), Some("2"), Some("y")];
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&typed, &mut asked)).unwrap();
        assert_eq!(
            asked,
            [
                "TM-1 is in old, which the chore Workflow does not have; move it to (todo, done): ",
                "TM-1 is in old, which the chore Workflow does not have; move it to (todo, done): ",
                "TM-2 is in todo, which requires area: ",
                "TM-3 is in todo, which requires area: ",
                "TM-3's type chore does not carry tag, which holds x; clear it? [y/N] ",
            ]
        );
        assert_eq!(output.text, "fixed 3, skipped 1; tm doctor lists them\n");
        let left: Vec<String> = broken(&here)
            .unwrap()
            .issues
            .iter()
            .map(IssueView::shown_key)
            .collect();
        assert_eq!(left, ["TM-2"]);
    }

    #[test]
    fn a_walk_stops_at_end_of_input_with_what_it_wrote() {
        let mut here = broken_three();
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&[Some("done"), None], &mut asked)).unwrap();
        assert_eq!(asked.len(), 2);
        assert_eq!(
            output.text,
            "fixed 1, then stopped; tm doctor lists what is left\n"
        );
        assert_eq!(broken(&here).unwrap().issues.len(), 2);
    }

    #[test]
    fn a_type_given_then_asks_for_a_status_its_workflow_has() {
        let at = here::fixture();
        let old =
            "  { id = \"todo\", category = \"todo\" },\n  { id = \"old\", category = \"todo\" },\n";
        scheme(&at, old, "");
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (tm_core::Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        moves::write(&mut here, &Move::to("TM-1", "old", None)).unwrap();
        // The built-in Scheme has no chore, and task's Workflow no old.
        scheme_file(&at, "");
        let mut here = here::open_at(&at).unwrap();
        let mut asked = Vec::new();
        let typed = [Some("task"), Some("")];
        let (output, _) = walk(&mut here, scripted(&typed, &mut asked)).unwrap();
        assert!(
            asked[1].starts_with("TM-1 is in old, which the task Workflow"),
            "{asked:?}"
        );
        assert_eq!(output.text, "fixed 0, skipped 1; tm doctor lists them\n");
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&[Some("todo")], &mut asked)).unwrap();
        assert_eq!(output.text, "fixed 1\n");
    }

    #[test]
    fn a_write_that_mends_nothing_counts_as_skipped() {
        let at = here::fixture();
        let todo = |requires: &str| {
            format!(
                "  {{ id = \"todo\", category = \"todo\"{requires} }},\n  {{ id = \"done\", category = \"done\" }},\n"
            )
        };
        scheme(&at, &todo(""), "");
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (tm_core::Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        scheme(&at, &todo(", requires = [\"priority\"]"), "");
        let mut here = here::open_at(&at).unwrap();
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&[Some("none")], &mut asked)).unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(output.text, "fixed 0, skipped 1; tm doctor lists them\n");
    }

    #[test]
    fn a_description_answered_with_its_template_counts_as_skipped() {
        let at = here::fixture();
        let todo = |requires: &str| {
            format!(
                "  {{ id = \"todo\", category = \"todo\"{requires} }},\n  {{ id = \"done\", category = \"done\" }},\n"
            )
        };
        scheme(&at, &todo(""), "");
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (tm_core::Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        let template = "description_template = \"Steps:\"\n";
        scheme(&at, &todo(", requires = [\"description\"]"), template);
        let mut here = here::open_at(&at).unwrap();
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&[Some("Steps:")], &mut asked)).unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(output.text, "fixed 0, skipped 1; tm doctor lists them\n");
        let mut asked = Vec::new();
        walk(&mut here, scripted(&[None], &mut asked)).unwrap();
        assert_eq!(
            asked,
            [
                "TM-1 is in todo, which requires description, and it is still its type's Description template: "
            ]
        );
    }

    #[test]
    fn a_missing_status_is_given_by_a_move() {
        let scheme = Scheme::built_in();
        let view = IssueView {
            id: uuid::Uuid::now_v7(),
            key: Some("TM-1".into()),
            project: tm_core::ProjectId::new(),
            category: None,
            fields: std::collections::BTreeMap::from([("type".into(), json!("task"))]),
            sets: std::collections::BTreeMap::new(),
            violations: Vec::new(),
            active_since_snooze: false,
        };
        let missing = Violation::MissingField {
            field: "status".into(),
        };
        let (fix, allowed) = command(&scheme, &view, &missing);
        assert_eq!(fix, "tm move TM-1 '<status>'");
        assert_eq!(
            allowed,
            scheme
                .workflow("task")
                .unwrap()
                .statuses
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>()
        );
        assert!(matches!(
            mend(&scheme, &view, &missing, "todo"),
            Some(Mend::Move(_))
        ));
        assert!(
            question(&scheme, &view, &missing)
                .starts_with("TM-1 has no Status; move it to (triage, todo")
        );
    }

    #[test]
    fn only_a_yes_clears_a_field_the_type_does_not_carry() {
        let mut here = broken_three();
        let typed = [Some("done"), Some(""), Some("2"), Some("n")];
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&typed, &mut asked)).unwrap();
        assert_eq!(output.text, "fixed 2, skipped 2; tm doctor lists them\n");
        let id = here.store.issue_by_key("TM-3").unwrap().unwrap();
        let view = here.store.issue(id).unwrap().unwrap();
        assert_eq!(view.fields.get("tag"), Some(&json!("x")));
    }

    #[test]
    fn a_yes_clears_every_value_of_a_field_of_several() {
        let at = here::fixture();
        let todo = "  { id = \"todo\", category = \"todo\" },\n";
        scheme(&at, todo, "");
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (tm_core::Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        for path in ["src/a.rs", "src/b.rs"] {
            let edit = Edit::giving("TM-1", "paths", path, true);
            edit::write(&mut here, "TM-1", &edit).unwrap();
        }
        scheme(&at, todo, "fields = [\"area\"]\n");
        let mut here = here::open_at(&at).unwrap();
        let mut asked = Vec::new();
        let (output, _) = walk(&mut here, scripted(&[Some("y")], &mut asked)).unwrap();
        assert_eq!(
            asked,
            [
                "TM-1's type chore does not carry paths, which holds src/a.rs, src/b.rs; clear it? [y/N] "
            ]
        );
        assert_eq!(output.text, "fixed 1\n");
        assert_eq!(broken(&here).unwrap().issues.len(), 0);
    }
}
