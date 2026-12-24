//! `tm move`: an Issue to another Status of its Workflow, with any `--set`
//! fields written in the same batch.

use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::op::ClaimAction;
use tm_core::scheme::{Category, Scheme, Workflow};
use tm_core::{Actor, Change, Op};
use tm_store::{Draft, IssueView, Store, StoreError, WriteOptions};

use crate::edit::{self, Changed};
use crate::error::CliError;
use crate::fields::{self, set, shown_value, split_pair, typed};
use crate::follow;
use crate::here::{self, Here};
use crate::output::Output;
use crate::show;

/// `--set FIELD=VALUE` for a move: the Status is the move's target.
pub(crate) fn field_value(pair: &str) -> Result<(String, String), String> {
    let (field, value) = split_pair(pair)?;
    match field.as_str() {
        "status" => Err("give the Status as the move's target, not --set".into()),
        "labels" => Err("labels holds several values; tm move cannot set it".into()),
        "parent" => Err("tm move cannot set parent".into()),
        _ => crate::fields::not_owned(&field).map(|()| (field, value)),
    }
}

#[derive(clap::Args, Clone)]
pub(crate) struct Move {
    /// The Issue's Key or full id.
    issue: String,
    /// The Status, by id or label, such as `in_progress`, `done` or "In
    /// Review"; `tm show ISSUE` lists those it can move to.
    status: String,
    /// Set a field in the same write, such as assignee=jace; FIELD=- reads
    /// the value from stdin. --assignee jace does the same.
    #[arg(long, value_name = "FIELD=VALUE", value_parser = field_value)]
    set: Vec<(String, String)>,
    /// Finish an Issue another Agent session holds a live Claim on, ending
    /// that Claim; only once that session has stopped work on it.
    #[arg(long)]
    force: bool,
    /// Refuse the write if a field it sets changed after this version, the
    /// one tm show printed when you read the Issue.
    #[arg(long, value_name = "VERSION")]
    if_version: Option<u64>,
}

impl Move {
    /// `tm move ISSUE STATUS --if-version VERSION`, as `tm tui` makes it.
    pub(crate) fn to(issue: &str, status: &str, if_version: Option<u64>) -> Self {
        Self {
            issue: issue.to_owned(),
            status: status.to_owned(),
            set: Vec::new(),
            force: false,
            if_version,
        }
    }
}

/// The version a write is based on: `given` by `--if-version`, else the one
/// `read` with the Issue. One too large for the log is ahead of any Issue,
/// and refused as such.
pub(crate) fn based_on(given: Option<u64>, read: i64) -> i64 {
    given.map_or(read, |given| i64::try_from(given).unwrap_or(i64::MAX))
}

/// A person at a terminal short of the fields the Status requires is asked
/// for them and the move tried again (design.md, Agents); piped text is
/// spent once read, so a move given any is not.
pub(crate) fn run(args: &Move) -> Result<Output, CliError> {
    crate::fields::given_once(args.set.iter().map(|(field, _)| field))?;
    asking(
        &here::Place::process()?,
        args.clone(),
        crate::prompt::Asking::new(&mut crate::prompt::at_terminal),
    )
}

fn asking(
    place: &here::Place,
    mut args: Move,
    mut ask: crate::prompt::Asking<'_>,
) -> Result<Output, CliError> {
    let piped = !crate::fields::piped(&args.set).is_empty();
    loop {
        let err = match here::write_at(place, |here| write(here, &args)) {
            Err(err) if !piped => err,
            done => return done,
        };
        let Some(given) = ask.anew(&err)? else {
            return Err(err);
        };
        // An answer takes the place of a value given that did not hold.
        args.set
            .retain(|(set, _)| !given.iter().any(|(field, _)| field == set));
        // short() picks the fix: tm move again, or an edit first.
        if err
            .fix
            .as_deref()
            .is_some_and(|fix| fix.starts_with("tm move"))
        {
            args.set.extend(given);
        } else {
            // The answers' fields may belong only to the type the move gives.
            let retype = args.set.iter().filter(|(field, _)| field == "type");
            let edit: Vec<_> = retype.cloned().chain(given).collect();
            crate::edit::give_answers(place, &args.issue, &err, &edit)?;
        }
    }
}

pub(crate) fn write(here: &mut Here, args: &Move) -> Result<(Output, Vec<String>), CliError> {
    let (reference, target) = (args.issue.as_str(), args.status.as_str());
    let (fields, force) = (args.set.as_slice(), args.force);
    let id = here.issue(reference)?;
    let (view, read) = here.store.issue_with_version(id)?.ok_or_else(|| {
        CliError::new("not_found", format!("no Issue is {reference}"))
            .with("kind", "issue")
            .with("reference", reference)
    })?;
    let scheme = here.store.schemes().of(view.project).clone();
    let based_on = based_on(args.if_version, read);
    let options = WriteOptions {
        force,
        based_on: Some(based_on),
        ..WriteOptions::default()
    };
    let issue_type = view.issue_type().unwrap_or_default().to_owned();
    let workflow = scheme.workflow(&issue_type).ok_or_else(|| {
        CliError::new(
            "invalid_value",
            format!("{reference} has no type the Scheme knows, so it has no Workflow to move in"),
        )
        .with("field", "type")
        .with("allowed", scheme.type_ids())
    })?;
    let status = status(workflow, &issue_type, target)?;
    let identity = here.writer()?;
    crate::fields::known(&scheme, fields.iter().map(|(field, _)| field))?;
    // A move into done or cancelled releases the Claim; a review status keeps
    // it (ADR 0009).
    let category = workflow.status(&status).map(|status| status.category);
    let finished = category.is_some_and(Category::is_closed);
    let forced = |err| CliError::past_claim(err, "tm move --force");
    refuse_entering(&scheme, (workflow, &view), (reference, &status), fields)?;
    if !crate::fields::piped(fields).is_empty() {
        let to = (status.as_str(), finished);
        refuse_early(here, &identity.actor, &view, to, args, based_on)?;
    }
    // Read once all else is checked, so a mistake keeps the piped text.
    let fields =
        crate::fields::read_resolved(here, &scheme, fields, ("leave the field out", None))?;

    let mut changes = vec![set("status", json!(status))];
    for (field, value) in &fields {
        changes.push(set(field, typed(&scheme, field, value)));
    }
    changes.retain(|change| match change {
        Change::SetField { field, value, .. } => !view
            .fields
            .get(field)
            .is_some_and(|before| edit::same(before, value)),
        _ => true,
    });
    // A finished Issue a Claim or a question still holds is let go by moving
    // it again.
    let lets_go = || -> Result<bool, StoreError> {
        let asked = view.fields.contains_key(tm_core::scheme::WAITING_ON);
        Ok(asked || here.store.claim_state(id)?.is_some())
    };
    if changes.is_empty() && !(finished && lets_go()?) {
        // A version not read from the Issue is a mistake even here.
        here.store.check_version(id, based_on, &[])?;
        return Ok((unchanged(here, &view)?, identity.warnings));
    }
    let draft = |change| Draft {
        actor: identity.actor.clone(),
        project: view.project,
        subject: id,
        change,
    };
    let drafts = || changes.iter().cloned().map(draft).collect::<Vec<_>>();
    let (ops, starts) = if category == Some(Category::Active) {
        let (written, starts) = here
            .store
            .write_starting_parents(&identity.actor, drafts(), id, &options)
            .map_err(forced)?;
        (here.passing(written), starts)
    } else if !finished {
        let written = here.store.write(drafts(), &options).map_err(forced)?;
        (here.passing(written), Vec::new())
    } else {
        let issue = (view.project, id);
        let written = here
            .store
            .finish(&identity.actor, issue, drafts(), (!force, &options))
            .map_err(held_elsewhere)?;
        let ops = here.passing(written);
        // Another session can release the Claim this move came to release.
        if ops.is_empty() {
            return Ok((unchanged(here, &view)?, identity.warnings));
        }
        (ops, Vec::new())
    };
    let mut shown = show::render(here, id)?;
    shown.text = lines(&here.store, &view, &ops)?;
    let shown = follow::report(&here.store, shown, starts, id)?;
    let output = here.undoable(shown, ops[0].op_id, &identity.actor)?;
    Ok((output, identity.warnings))
}

/// Refuses, before stdin is read, entering `status` by a move its Workflow
/// does not allow or without the fields it requires and `given` does not
/// give. An Issue already there stays editable, as the store allows.
fn refuse_entering(
    scheme: &Scheme,
    (workflow, view): (&Workflow, &IssueView),
    (reference, status): (&str, &str),
    given: &[(String, String)],
) -> Result<(), CliError> {
    let from = view.fields.get("status").and_then(Value::as_str);
    if from == Some(status) {
        return Ok(());
    }
    if let Some(refused) = tm_store::refused_move(workflow, from, status) {
        return Err(refused.into());
    }
    // Judged as the Issue's type will be, since a type carries its own fields.
    let mut moved = view.clone();
    // A type read from stdin is judged as the Issue's current type.
    if let Some((_, issue_type)) = given
        .iter()
        .find(|(field, value)| field == "type" && value != "-")
    {
        moved.fields.insert("type".into(), json!(issue_type));
    }
    let supplied = |name: &str| {
        given.iter().any(|(field, value)| {
            field == name && !value.trim().is_empty() && !(name == "priority" && value == "none")
        })
    };
    let lacking: Vec<String> = moved
        .lacking(scheme, status)
        .into_iter()
        .filter(|name| !supplied(name))
        .collect();
    if lacking.is_empty() {
        Ok(())
    } else {
        Err(short(
            scheme,
            (reference, status),
            given,
            (&moved, &lacking),
        ))
    }
}

/// `missing_fields` for a move into `status` short of `lacking`, with a fix
/// that moves again with them given, or, when `tm move --set` cannot give
/// one, the edit that gives them first.
fn short(
    scheme: &Scheme,
    (reference, status): (&str, &str),
    given: &[(String, String)],
    (moved, lacking): (&IssueView, &[String]),
) -> CliError {
    let short = fields::Lacking::of(scheme, moved, lacking);
    let placeholders = short.placeholders();
    let (fix, then): (Vec<String>, &str) = if lacking
        .iter()
        .all(|name| fields::moves_can_set(scheme, name))
    {
        let words = ["tm", "move", reference, status].map(fields::quoted);
        let set = given
            .iter()
            .filter(|(name, _)| !lacking.contains(name))
            .map(|(name, value)| format!("--set={}", fields::quoted(&format!("{name}={value}"))));
        (
            words.into_iter().chain(set).chain(placeholders).collect(),
            "",
        )
    } else {
        let words = ["tm", "edit", reference].map(fields::quoted);
        (
            words.into_iter().chain(placeholders).collect(),
            ", then move it again",
        )
    };
    CliError::new(
        "missing_fields",
        format!(
            "{reference} cannot enter {status} without {}; give them{then}",
            short.named()
        ),
    )
    .with("target", status)
    .with("fields", short.described())
    .fix(fix.join(" "))
}

fn unchanged(here: &Here, view: &IssueView) -> Result<Output, CliError> {
    let name = view.shown_key();
    let mut output = show::render(here, view.id)?;
    output.text = format!("{name}: nothing changed\n");
    output.data["batch"] = Value::Null;
    Ok(output)
}

/// A finish refused for another session's Claim says what overrides it, in
/// the message and never as a `fix`, so it is not run by rote.
fn held_elsewhere(err: StoreError) -> CliError {
    let refused = matches!(err, StoreError::AlreadyClaimed { .. });
    let mut err = CliError::from(err);
    if refused {
        err.message
            .push_str("; finishing it would end that Claim, which tm move --force does");
    }
    err
}

/// Refuses a move to `status` as its write would, before piped text is read,
/// since a refusal after would lose it; the write checks again.
fn refuse_early(
    here: &Here,
    actor: &Actor,
    view: &IssueView,
    (status, finished): (&str, bool),
    args: &Move,
    based_on: i64,
) -> Result<(), CliError> {
    let scheme = here.store.schemes().of(view.project);
    let set = crate::fields::resolved(here, scheme, &args.set, None)?;
    let mut written = crate::fields::written(scheme, view, &set, &[]);
    let moves = !view
        .fields
        .get("status")
        .is_some_and(|before| edit::same(before, &json!(status)));
    if moves {
        written.push("status");
        let from = view.fields.get("status").and_then(Value::as_str);
        if let Some(refused) = view
            .workflow(scheme)
            .and_then(|workflow| tm_store::refused_move(workflow, from, status))
        {
            return Err(refused.into());
        }
    }
    if finished {
        if !args.force {
            here.store
                .check_finish(actor, view.id)
                .map_err(held_elsewhere)?;
        }
    } else {
        here.store
            .check_protected(actor, view.id, &written, args.force)
            .map_err(|err| CliError::past_claim(err, "tm move --force"))?;
    }
    Ok(here.store.check_version(view.id, based_on, &written)?)
}

/// A line for each field the move set, as `tm edit` prints them, and one for
/// a released Claim; `--json` keeps the whole Issue.
fn lines(store: &Store, view: &IssueView, ops: &[Op]) -> Result<String, CliError> {
    let name = view.shown_key();
    let scheme = store.schemes().of(view.project);
    let mut text = String::new();
    let written = ops
        .iter()
        .filter(|op| op.subject == view.id)
        .filter_map(|op| op.change().ok());
    let mut told = HashSet::new();
    for change in written {
        // Lifting a question's Gate clears `waiting_on`, its projection, as
        // does every other question the move settles.
        let set = match change {
            Change::SetField { field, value, .. } => Some((field, value)),
            Change::LiftGate { lifted: true, .. } if view.waiting_on().is_some() => {
                Some((tm_core::scheme::WAITING_ON.to_owned(), Value::Null))
            }
            _ => None,
        };
        if let Some((field, value)) = set {
            let before = view.fields.get(&field).cloned().unwrap_or(Value::Null);
            if edit::same(&before, &value) || !told.insert(field.clone()) {
                continue;
            }
            let line = edit::summary(&Changed {
                before: shown_value(store, scheme, &field, before)?,
                after: shown_value(store, scheme, &field, value)?,
                field,
            });
            let _ = writeln!(text, "{name}  {line}");
        }
    }
    // A move to an active Status may also carry renewals of other Claims.
    if ops.iter().any(|op| {
        op.subject == view.id
            && matches!(
                op.change(),
                Ok(Change::Claim {
                    action: ClaimAction::Release { .. }
                })
            )
    }) {
        let _ = writeln!(text, "{name}  Claim released");
    }
    if text.is_empty() {
        let _ = writeln!(text, "{name}: nothing changed");
    }
    Ok(text)
}

/// The Status `target` names in `workflow`, by id or label without case. A
/// category name is refused with that category's Statuses, never guessed.
fn status(workflow: &Workflow, issue_type: &str, target: &str) -> Result<String, CliError> {
    if let Some(status) = workflow.named(target) {
        return Ok(status.id.clone());
    }
    let category = Category::ALL
        .into_iter()
        .find(|category| category.id().eq_ignore_ascii_case(target))
        .filter(|category| workflow.of_category(*category).next().is_some());
    let allowed: Vec<String> = match category {
        Some(category) => workflow
            .of_category(category)
            .map(|status| status.id.clone())
            .collect(),
        None => workflow
            .statuses
            .iter()
            .map(|status| status.id.clone())
            .collect(),
    };
    let message = match category {
        Some(_) => format!(
            "{target} is a Status category; for Issue type {issue_type} it is one of: {}",
            allowed.join(", ")
        ),
        None => format!(
            "{target:?} is not a Status of Issue type {issue_type}; one of: {}",
            allowed.join(", ")
        ),
    };
    Err(CliError::new("invalid_value", message)
        .with("field", "status")
        .with("allowed", allowed))
}

#[cfg(test)]
mod tests {
    use tm_core::Scheme;

    use super::*;
    use crate::prompt::Asking;

    #[test]
    fn an_answer_is_given_by_set_or_by_the_edit_the_refusal_names() {
        let at = here::fixture();
        here::fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (Actor::human("jace"), here.project().unwrap());
        for title in ["a", "b"] {
            here.store
                .create_issue(&jace, project, "chore", title)
                .unwrap();
        }
        drop(here);
        here::fixture_scheme(&at, &here::gated_scheme(["", "\"area\"", "\"tags\""]));

        let mut ask = here::answering(&[("area", "3")]);
        asking(&at, Move::to("TM-1", "doing", None), Asking::new(&mut ask)).unwrap();
        let moved = here::fixture_issue(&at, "TM-1");
        assert_eq!(moved.fields["status"], "doing");
        assert_eq!(moved.fields["area"], json!(3));

        // tm move --set cannot give a field of several values.
        let mut ask = here::answering(&[("tags", "x")]);
        asking(&at, Move::to("TM-2", "review", None), Asking::new(&mut ask)).unwrap();
        let moved = here::fixture_issue(&at, "TM-2");
        assert_eq!(moved.fields["status"], "review");
        assert!(moved.sets["tags"].contains_key("x"), "{:?}", moved.sets);
    }

    #[test]
    fn a_move_given_a_version_still_lands_after_the_edit_first() {
        let at = here::fixture();
        here::fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (Actor::human("jace"), here.project().unwrap());
        let (id, _) = here
            .store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        let (_, version) = here.store.issue_with_version(id).unwrap().unwrap();
        drop(here);
        here::fixture_scheme(&at, &here::gated_scheme(["", "", "\"tags\""]));

        // The edit raises the Issue's version, but changes no field the move sets.
        let version = Some(u64::try_from(version).unwrap());
        let mut ask = here::answering(&[("tags", "x")]);
        asking(
            &at,
            Move::to("TM-1", "review", version),
            Asking::new(&mut ask),
        )
        .unwrap();
        let moved = here::fixture_issue(&at, "TM-1");
        assert_eq!(moved.fields["status"], "review");
        assert!(moved.sets["tags"].contains_key("x"), "{:?}", moved.sets);
    }

    #[test]
    fn the_answers_edit_carries_the_type_the_move_gives() {
        let at = here::fixture();
        here::fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        drop(here);
        let gated = here::gated_scheme(["", "", "\"tags\""]);
        let types =
            "fields = [\"area\"]\n\n[types.bug]\nworkflow = \"gated\"\nfields = [\"tags\"]\n";
        here::fixture_scheme(&at, &format!("{gated}{types}"));

        let mut args = Move::to("TM-1", "review", None);
        args.set = vec![("type".into(), "bug".into())];
        let mut ask = here::answering(&[("tags", "x")]);
        asking(&at, args, Asking::new(&mut ask)).unwrap();
        let moved = here::fixture_issue(&at, "TM-1");
        assert_eq!(
            (&moved.fields["type"], &moved.fields["status"]),
            (&json!("bug"), &json!("review"))
        );
        assert!(moved.sets["tags"].contains_key("x"), "{:?}", moved.sets);
    }

    #[test]
    fn an_answer_written_as_an_edit_takes_the_place_of_the_moves_own_value() {
        let at = here::fixture();
        here::fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        drop(here);
        here::fixture_scheme(&at, &here::gated_scheme(["", "", "\"priority\", \"tags\""]));

        let mut args = Move::to("TM-1", "review", None);
        args.set = vec![("priority".into(), "none".into())];
        let mut ask = here::answering(&[("priority", "high"), ("tags", "x")]);
        asking(&at, args, Asking::new(&mut ask)).unwrap();
        let moved = here::fixture_issue(&at, "TM-1");
        assert_eq!(moved.fields["status"], "review");
        assert_eq!(moved.fields["priority"], "high");
    }

    #[test]
    fn a_refusal_naming_a_field_answered_before_is_not_asked_again() {
        let at = here::fixture();
        here::fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        drop(here);
        here::fixture_scheme(&at, &here::gated_scheme(["", "", "\"priority\", \"tags\""]));

        let mut asked = 0;
        let mut ask = |_: &CliError| {
            asked += 1;
            if asked > 3 {
                return Ok(None);
            }
            // Lands as the edit, then holds nothing the Status counts.
            Ok(Some(vec![
                ("priority".into(), "none".into()),
                ("tags".into(), "x".into()),
            ]))
        };
        let Err(err) = asking(&at, Move::to("TM-1", "review", None), Asking::new(&mut ask)) else {
            panic!("moved");
        };
        assert_eq!((err.code, asked), ("missing_fields", 1));
    }

    #[test]
    fn a_finished_issue_still_waiting_on_a_question_is_let_go_by_moving_it_again() {
        let at = here::fixture();
        let mut here = here::open_at(&at).unwrap();
        let jace = Actor::human("jace");
        let project = here.project().unwrap();
        let (id, _) = here
            .store
            .create_issue(&jace, project, "task", "alpha")
            .unwrap();
        write(&mut here, &Move::to("TM-1", "done", None)).unwrap();
        let question = || Change::AddGate {
            gate: tm_core::gate::Gate::Human { of: "kim".into() },
        };
        let asked = [set("waiting_on", json!("jace")), question(), question()];
        let asked = asked.map(|change| Draft {
            actor: jace.clone(),
            project,
            subject: id,
            change,
        });
        let written = here.store.append_all(asked.into()).unwrap();
        here.passing(written);
        let (output, _) = write(&mut here, &Move::to("TM-1", "done", None)).unwrap();
        assert!(
            output.text.starts_with("TM-1  waiting_on:"),
            "{}",
            output.text
        );
        let cleared = output.text.matches("waiting_on:").count();
        assert_eq!(cleared, 1, "{}", output.text);
        let view = here.store.issue(id).unwrap().unwrap();
        assert_eq!(view.fields.get("waiting_on"), None);
    }

    #[test]
    fn a_target_is_a_status_by_id_or_label_and_a_category_is_never_guessed() {
        let scheme = Scheme::built_in();
        let workflow = scheme.workflow("task").unwrap();
        assert_eq!(
            status(workflow, "task", "in_progress").unwrap(),
            "in_progress"
        );
        assert_eq!(
            status(workflow, "task", "In Progress").unwrap(),
            "in_progress"
        );
        assert_eq!(status(workflow, "task", "DONE").unwrap(), "done");
        let err = status(workflow, "task", "active").unwrap_err();
        assert_eq!(err.code, "invalid_value");
        assert_eq!(err.details["allowed"], json!(["in_progress", "in_review"]));
        let err = status(workflow, "task", "shipped").unwrap_err();
        assert_eq!(
            err.details["allowed"].as_array().unwrap().len(),
            workflow.statuses.len()
        );
    }
}
