//! `tm start`: claim an Issue and begin it in one batch, so one `tm undo`
//! reverts both.

use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::scheme::Category;
use tm_core::{Actor, Change, Op, Scheme};
use tm_store::workspace::BranchPrefix;
use tm_store::{Claim, Draft, IssueView, Lineage, ParentStart, WriteOptions};
use uuid::Uuid;

use crate::claim::{self, Lasts};
use crate::edit::{self, Changed};
use crate::error::CliError;
use crate::fields::{self, set};
use crate::follow;
use crate::here::{self, Here};
use crate::output::Output;
use crate::show;

/// What starting an Issue changes on it, beside its Claim.
#[derive(Default)]
pub(crate) struct Begun {
    /// The Issue as the write read it.
    issue: Option<IssueView>,
    changes: Vec<Change>,
    warnings: Vec<String>,
    /// Its parents the write started too.
    starts: Vec<ParentStart>,
}

pub(crate) struct Started {
    pub(crate) id: Uuid,
    pub(crate) claim: Option<Claim>,
    /// A Claim this session already held, kept rather than taken again.
    pub(crate) held: Option<Claim>,
    pub(crate) ops: Vec<Op>,
    pub(crate) begun: Begun,
}

/// A person at a terminal short of the fields starting requires is asked for
/// them (design.md, Agents); they are written as the edit the refusal names,
/// its own batch, and the start tried again.
pub(crate) fn run(reference: &str, lasts: &Lasts) -> Result<Output, CliError> {
    asking(
        &here::Place::process()?,
        reference,
        lasts,
        crate::prompt::Asking::new(&mut crate::prompt::at_terminal),
    )
}

fn asking(
    place: &here::Place,
    reference: &str,
    lasts: &Lasts,
    mut ask: crate::prompt::Asking<'_>,
) -> Result<Output, CliError> {
    loop {
        let err = match here::write_at(place, |here| write(here, reference, lasts)) {
            Err(err) => err,
            done => return done,
        };
        let Some(given) = ask.anew(&err)? else {
            return Err(err);
        };
        edit::give_answers(place, reference, &err, &given)?;
    }
}

fn write(
    here: &mut Here,
    reference: &str,
    lasts: &Lasts,
) -> Result<(Output, Vec<String>), CliError> {
    let id = here.issue(reference)?;
    let view = here.store.issue(id)?;
    if let Some(waiting) = view
        .as_ref()
        .and_then(|view| view.waiting_on().map(str::to_owned))
    {
        return Err(CliError::new(
            "waiting",
            format!("{reference} waits on {waiting}'s answer; tm next takes other work"),
        )
        .with("waiting_on", waiting));
    }
    if let Some(gate) = here.store.gates(id)?.into_iter().find(|gate| gate.holds) {
        return Err(CliError::new(
            "gated",
            format!(
                "a Gate holds {reference} back {}; tm gate {reference} --lift {} lifts it",
                crate::output::gate_wait(&gate.gate),
                crate::output::short(gate.id)
            ),
        )
        .with("gate", gate.id.to_string()));
    }
    if let Some(view) = &view {
        no_way_in(here.store.schemes().of(view.project), view, reference)?;
    }
    let identity = here.writer()?;
    let actor = identity.actor.clone();
    let drafts = |lineage: &Lineage| begin(&actor, lineage);
    let mut branch_warning = None;
    // A human starts the work without a Claim, which only an Agent holds.
    let (claim, held, ops, begun) = if actor.is_agent() {
        let taking;
        (taking, branch_warning) = lasts.taking(here);
        let written = here.store.take_with(&actor, id, taking, drafts)?;
        let started = here.passing(written);
        let (taken, kept) = if started.kept {
            (None, Some(started.claim))
        } else {
            (Some(started.claim), None)
        };
        (taken, kept, started.ops, started.made)
    } else {
        let options = WriteOptions::default();
        let (written, begun) = here
            .store
            .append_with_lineage(Vec::new(), id, &options, drafts)?;
        (None, None, here.passing(written), begun)
    };
    let started = Started {
        id,
        claim,
        held,
        ops,
        begun,
    };
    let output = report(here, &actor, reference, started)?;
    let mut warnings = identity.warnings;
    warnings.extend(branch_warning);
    Ok((output, warnings))
}

/// What a start wrote, as `tm start` and `tm next` print it: the Claim, the
/// changes, a branch name and the Issue.
pub(crate) fn report(
    here: &mut Here,
    actor: &Actor,
    reference: &str,
    started: Started,
) -> Result<Output, CliError> {
    let Started {
        id,
        claim,
        held,
        ops,
        mut begun,
    } = started;
    // Warned even when the start writes no field the Claim protects.
    if !actor.is_agent()
        && let Some(state) = here.store.claim_state(id)?
        && let Some(other) = state.held()
    {
        let key = begun.issue.as_ref().and_then(|issue| issue.key.as_deref());
        begun.warnings.push(claim::held_warning(key, other));
    }
    let issue = begun.issue.ok_or_else(|| {
        CliError::new("not_found", format!("no Issue is {reference}"))
            .with("kind", "issue")
            .with("reference", reference)
    })?;
    let name = tm_store::shown_key(issue.key.as_deref(), id);
    let mut text = String::new();
    if let Some(held) = &held {
        let _ = writeln!(text, "{name} is already claimed by {}", claim::holder(held));
    }
    let release = claim.as_ref().map(|claim| {
        let (claimed, release) = claim::taken_lines(&name, claim);
        text.push_str(&claimed);
        release
    });
    // The store ends the snooze, so only the operations say so.
    let unsnoozed = (ops.iter())
        .filter(|op| op.subject == id)
        .filter_map(|op| op.change().ok())
        .filter(|change| change.field() == Some(tm_core::snooze::FIELD));
    for change in begun.changes.iter().cloned().chain(unsnoozed) {
        if let Change::SetField { field, value, .. } = &change {
            let before = issue.fields.get(field).cloned().unwrap_or(Value::Null);
            let line = edit::summary(&Changed {
                field: field.clone(),
                before,
                after: value.clone(),
            });
            let _ = writeln!(text, "{name}  {line}");
        }
    }
    if claim.is_none() && held.is_none() && begun.changes.is_empty() {
        let _ = writeln!(text, "{name}: nothing changed");
    }
    text.extend(release);
    let (use_prefix, guess_failed) = match here.found.file.branch_prefix {
        BranchPrefix::Always => (true, None),
        BranchPrefix::Never => (false, None),
        BranchPrefix::Auto => match prefixed(&here.found.dir) {
            Ok(prefixed) => (prefixed, None),
            Err(err) => (
                false,
                Some(format!(
                    "could not read the repo's branches to guess a prefix ({}); set branch_prefix = \"always\" or \"never\" in .config/tm.toml",
                    err.message
                )),
            ),
        },
    };
    let branch = branch(&issue, use_prefix);
    if let Some(branch) = &branch {
        let _ = writeln!(text, "a branch for it: git switch -c {branch}");
    }
    let mut shown = show::render(here, id)?;
    shown.text = text;
    shown.data["branch"] = json!(branch);
    shown.warnings.extend(begun.warnings);
    shown.warnings.extend(guess_failed);
    let shown = follow::report(&here.store, shown, begun.starts, id)?;
    match ops.first() {
        Some(op) => here.undoable(shown, op.op_id, actor),
        None => Ok(shown),
    }
}

/// Refuses starting an Issue in triage or todo whose Workflow has an active
/// Status but allows none from where it is, naming the moves it does allow,
/// or whose first active Status requires fields it lacks, with the edit that
/// gives them.
pub(crate) fn no_way_in(
    scheme: &Scheme,
    view: &IssueView,
    reference: &str,
) -> Result<(), CliError> {
    if !matches!(view.category, Some(Category::Triage | Category::Todo)) {
        return Ok(());
    }
    let from = view.fields.get("status").and_then(Value::as_str);
    let issue_type = view.issue_type().unwrap_or_default();
    match follow::first(scheme, issue_type, from, Category::Active) {
        Err(follow::NoMove {
            reason,
            allowed: Some(allowed),
        }) => Err(CliError::new(
            "invalid_value",
            format!("{reference} cannot start: {reason}"),
        )
        .with("field", "status")
        .with("allowed", allowed)),
        Ok(to) => {
            let lacking = view.lacking_to_start(scheme, &to);
            if lacking.is_empty() {
                return Ok(());
            }
            let short = fields::Lacking::of(scheme, view, &lacking);
            let fix = ["tm", "edit", reference]
                .map(fields::quoted)
                .into_iter()
                .chain(short.placeholders());
            Err(CliError::new(
                "missing_fields",
                format!(
                    "{reference} cannot start: {to} requires {}; give them, then start it again",
                    short.named()
                ),
            )
            .with("target", to)
            .with("fields", short.described())
            .fix(fix.collect::<Vec<_>>().join(" ")))
        }
        Err(_) => Ok(()),
    }
}

/// The drafts that begin `lineage`'s first Issue: moving it out of triage or
/// todo into its first active Status, and its parents with it, and making the
/// human `actor` works for its Assignee when it has none.
pub(crate) fn begin(actor: &Actor, lineage: &Lineage) -> (Vec<Draft>, Begun) {
    let Some((issue, scheme)) = lineage
        .issues()
        .first()
        .and_then(|issue| Some((issue, lineage.scheme(issue.id)?)))
    else {
        return (Vec::new(), Begun::default());
    };
    let mut begun = Begun::default();
    let name = issue.shown_key();
    let mut moved = false;
    if matches!(issue.category, Some(Category::Triage | Category::Todo)) {
        let issue_type = issue.issue_type().unwrap_or_default();
        let from = issue.fields.get("status").and_then(Value::as_str);
        match follow::first(scheme, issue_type, from, Category::Active) {
            Ok(to) => {
                begun.changes.push(set("status", json!(to)));
                moved = true;
            }
            Err(no) => begun
                .warnings
                .push(format!("{name} was not moved: {}", no.reason)),
        }
    } else if follow::finished(issue) {
        begun.warnings.push(format!(
            "{name} was not moved: it is finished; tm move reopens it"
        ));
    }
    if issue.fields.get("assignee").is_none_or(Value::is_null) {
        begun.changes.push(set("assignee", json!(actor.for_whom())));
    }
    let mut drafts: Vec<Draft> = begun
        .changes
        .iter()
        .map(|change| Draft {
            actor: actor.clone(),
            project: issue.project,
            subject: issue.id,
            change: change.clone(),
        })
        .collect();
    if moved {
        let (more, starts) = lineage.start_parents(actor);
        drafts.extend(more);
        begun.starts = starts;
    }
    begun.issue = Some(issue.clone());
    (drafts, begun)
}

/// A branch name for `issue`: its Key and the first words of its title, such
/// as `tm-64-claim-and-start-work`. Only a suggestion; tm creates no branch.
fn branch(issue: &IssueView, prefixed: bool) -> Option<String> {
    let key = issue.key.as_deref()?.to_ascii_lowercase();
    let title = issue
        .fields
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .replace(['\'', '’'], "");
    let words: Vec<String> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(5)
        .map(str::to_owned)
        .collect();
    let name = std::iter::once(key)
        .chain(words)
        .collect::<Vec<_>>()
        .join("-");
    if !prefixed {
        return Some(name);
    }
    let kind = match issue.issue_type() {
        Some("bug") => "fix",
        _ => "feat",
    };
    Some(format!("{kind}/{name}"))
}

/// Whether most of the repository's branches at `dir`, local and remote,
/// other than `main`, `master` and `HEAD`, are named `word/…`.
fn prefixed(dir: &std::path::Path) -> Result<bool, CliError> {
    // One for-each-ref cannot name the remotes, and a remote's name may hold a slash.
    let (refs, remotes) = std::thread::scope(|scope| {
        let remotes = scope.spawn(|| crate::scan::git(dir, &["remote"]));
        let refs = crate::scan::git(
            dir,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
        );
        let remotes = remotes
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (refs, remotes)
    });
    let (refs, remotes) = (refs?, remotes?);
    let names: Vec<&str> = refs
        .lines()
        .filter_map(|full| {
            full.strip_prefix("refs/heads/").or_else(|| {
                let rest = full.strip_prefix("refs/remotes/")?;
                remotes
                    .lines()
                    .filter_map(|remote| rest.strip_prefix(remote)?.strip_prefix('/'))
                    .min_by_key(|name| name.len())
            })
        })
        .filter(|name| !["main", "master", "HEAD"].contains(name))
        .collect();
    let slashed = names.iter().filter(|name| name.contains('/')).count();
    Ok(slashed * 2 > names.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Asking;

    #[test]
    fn answers_are_written_as_the_edit_the_refusal_names_then_it_starts() {
        let at = here::fixture();
        here::fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let mut here = here::open_at(&at).unwrap();
        let (jace, project) = (Actor::human("jace"), here.project().unwrap());
        here.store
            .create_issue(&jace, project, "chore", "a")
            .unwrap();
        drop(here);
        here::fixture_scheme(&at, &here::gated_scheme(["", "\"area\", \"tags\"", ""]));

        let mut ask = here::answering(&[("area", "3"), ("tags", "x")]);
        asking(&at, "TM-1", &Lasts::default(), Asking::new(&mut ask)).unwrap();
        let started = here::fixture_issue(&at, "TM-1");
        assert_eq!(started.fields["status"], "doing");
        assert_eq!(started.fields["area"], json!(3));
        assert!(started.sets["tags"].contains_key("x"), "{:?}", started.sets);
    }
}
