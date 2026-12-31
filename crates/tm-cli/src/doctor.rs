//! `tm doctor`: damage to the store and its backups, a Scheme file that
//! cannot be read, logged operations that did not apply, lost Claims apart,
//! and the Issues that break their Scheme, by Project and rule.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::ProjectId;
use tm_core::violation::Violation;
use tm_store::workspace::{self, Workspace, WorkspaceError};
use tm_store::{IssueView, StoreError, Unapplied};

use crate::backup::Standing;
use crate::damage::Damage;
use crate::error::{CliError, MISSING_TABLE};
use crate::here::{self, Here};
use crate::list;
use crate::output::{Output, printable};

/// The Issues each rule of each Project's Scheme catches, by Key.
type ByRule = BTreeMap<(String, Violation), Vec<String>>;

/// The Projects this repo maps with their current keys, their Issues, and
/// how many Issues of other Projects were left out: their Scheme can live
/// in another repo's file, so here they would be judged by one nobody gave
/// them.
pub(crate) struct RepoIssues {
    pub(crate) projects: Vec<(ProjectId, String)>,
    pub(crate) issues: Vec<IssueView>,
    pub(crate) unchecked: usize,
}

fn repo_issues(here: &Here) -> Result<RepoIssues, StoreError> {
    let projects = here.repo_projects()?;
    let (issues, other): (Vec<IssueView>, Vec<IssueView>) = (here.store.every_issue()?)
        .into_iter()
        .partition(|issue| projects.iter().any(|(id, _)| *id == issue.project));
    Ok(RepoIssues {
        projects,
        issues,
        unchecked: other.len(),
    })
}

/// Why no Issue can be checked.
pub(crate) enum Unchecked {
    Store(StoreError),
    Unmapped,
}

impl Unchecked {
    /// What finishes "Issues are not checked against their Scheme ...".
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Store(err) => format!("as the store could not read them: {err}"),
            Self::Unmapped => "as this repo maps no Project the Workspace has".to_owned(),
        }
    }
}

/// The Issues to check, `tm doctor`'s and `tm fix`'s alike, or why none can
/// be.
pub(crate) fn scoped(here: &Here) -> Result<RepoIssues, Unchecked> {
    let read = repo_issues(here).map_err(Unchecked::Store)?;
    if read.projects.is_empty() {
        return Err(Unchecked::Unmapped);
    }
    Ok(read)
}

/// The all-clear for the Projects `read` checked.
pub(crate) fn fits(read: &RepoIssues) -> String {
    let keys: Vec<&str> = read.projects.iter().map(|(_, key)| key.as_str()).collect();
    format!("every Issue in {} fits its Scheme", keys.join(", "))
}

/// What `read` left out, when it left any out.
pub(crate) fn unchecked_line(read: &RepoIssues) -> Option<String> {
    match read.unchecked {
        0 => None,
        1 => Some("1 Issue of a Project this repo does not map was not checked; tm doctor where it is mapped checks it".to_owned()),
        n => Some(format!("{n} Issues of Projects this repo does not map were not checked; tm doctor where they are mapped checks them")),
    }
}

/// Why no Issue was judged, and whether something broken is why.
struct Unjudged {
    why: String,
    cause: Cause,
}

#[derive(PartialEq, Eq)]
enum Cause {
    Scheme,
    Store,
    /// Nothing is broken: this repo maps no Project here.
    Unmapped,
}

fn judge(here: &Here, fault: bool) -> Result<(RepoIssues, ByRule), Unjudged> {
    // A Scheme that cannot be read leaves the built-in one, which would
    // judge every Issue by rules nobody configured.
    if fault {
        return Err(Unjudged {
            why: "until the Scheme can be read".to_owned(),
            cause: Cause::Scheme,
        });
    }
    let read = scoped(here).map_err(|why| Unjudged {
        why: why.reason(),
        cause: match why {
            Unchecked::Store(_) => Cause::Store,
            Unchecked::Unmapped => Cause::Unmapped,
        },
    })?;
    let by_rule = by_rule(&read);
    Ok((read, by_rule))
}

/// How the Issues stand against their Scheme, or why none was judged. Tables
/// in a damaged file may hold fewer Issues than there are, so no all-clear is
/// given from them.
fn write_judged(
    text: &mut String,
    judged: &Result<(RepoIssues, ByRule), Unjudged>,
    damage: &Damage,
) {
    match judged {
        Err(none) => {
            let why = &none.why;
            let _ = writeln!(text, "Issues are not checked against their Scheme {why}");
            if matches!(none.cause, Cause::Store) && damage.none() {
                text.push_str("the log is sound, and tm rebuild makes every table again from it\n");
            }
        }
        Ok((read, by_rule)) => {
            if by_rule.is_empty() {
                if damage.file_sound() {
                    let _ = writeln!(text, "{}", fits(read));
                }
            } else {
                text.push_str("Issues that break their Scheme, by rule:\n");
                for ((project, violation), issues) in by_rule {
                    let broken = list::broken(violation);
                    let _ = writeln!(text, "  {project}  {broken}: {}", issues.join(", "));
                }
                text.push_str("tm fix mends them\n");
            }
            if let Some(line) = unchecked_line(read) {
                let _ = writeln!(text, "{line}");
            }
        }
    }
}

/// The report on a store that did not open, when it is damaged; else `err`,
/// which says what to do about it.
fn unopened(err: CliError) -> Result<Output, CliError> {
    let (home, _, found) = here::find()?;
    let workspace = Workspace::at(&home, found.file.workspace);
    let why = match workspace::workspace_for(&home, &found) {
        // It opens, and something read after that failed.
        Ok(_) => None,
        Err(WorkspaceError::IncompleteWorkspace { .. }) => {
            Some(if workspace.store_path().exists() {
                "store.db is not a tm store".to_owned()
            } else {
                "store.db is missing".to_owned()
            })
        }
        // The Snapshot was read instead, so `err` is about that.
        Err(WorkspaceError::OpenStore { source, .. })
            if source.is_refused() && err.code != "read_only" =>
        {
            let message = format!(
                "this process may not open the store, and its Snapshot cannot be read: {}; run tm doctor where tm may open the store",
                err.message
            );
            return Err(CliError::new("read_only", message));
        }
        Err(WorkspaceError::OpenStore { source, .. }) if source.is_damage() => {
            Some(source.to_string())
        }
        Err(_) => return Err(err),
    };
    let mut damage = if workspace.store_path().exists() {
        Damage::find(&home, &workspace, None, false)?
    } else {
        Damage::sound_so_far()
    };
    if damage.none() {
        match why {
            // Its fix makes the table again: every one comes from the log.
            Some(why) if err.code != MISSING_TABLE => {
                damage = Damage::unopened(&home, &workspace, damage.into_found(), why);
            }
            _ => return Err(err),
        }
    }
    let mut text = String::new();
    damage.write(&mut text);
    let data = json!({
        "healthy": false,
        "damaged": damage.records_json(),
        "file_faults": damage.faults(),
        "store_checked": damage.store_checked,
        "backups": damage.backups_json(),
        "newest_backup": null,
        "kept_backups": null,
        "scheme": null,
        "lost_claims": null,
        "problems": null,
        "violations": null,
        "unchecked": null,
        "not_checked": format!("the store does not open: {}", err.message),
    });
    let mut output = Output::new(text, data);
    output.unhealthy = true;
    Ok(output)
}

/// `strict` counts Violations, or no Issue checked, as unhealthy.
pub(crate) fn run(strict: bool) -> Result<Output, CliError> {
    let (here, fault) = match here::read_past_scheme() {
        Ok(read) => read,
        Err(err) => return unopened(err),
    };
    let today = jiff::ZonedDateTime::now().date();
    // Before the log is read, as `against` needs.
    let standing = Standing::of(&here.home, here.workspace.id, today);
    let damage = Damage::find(
        &here.home,
        &here.workspace,
        Some(&here.store),
        here.snapshot.is_some(),
    )?;
    let (lost, problems): (Vec<Unapplied>, Vec<Unapplied>) = here
        .store
        .unapplied()?
        .into_iter()
        .partition(Unapplied::is_lost_claim);
    let entry = |row: &Unapplied| -> Value {
        json!({ "seq": row.seq, "op_id": row.op_id, "reason": row.reason })
    };
    let scheme = fault
        .as_ref()
        .map(|fault| json!({ "path": fault.path.display().to_string(), "line": fault.line, "message": fault.message }));
    let judged = judge(&here, fault.is_some());
    let (violations, unchecked) = match &judged {
        Ok((RepoIssues { unchecked, .. }, by_rule)) => {
            let rules: Vec<Value> = by_rule
                .iter()
                .map(|((project, violation), issues)| {
                    let mut rule = json!(violation);
                    rule["project"] = json!(project);
                    rule["issues"] = json!(issues);
                    rule
                })
                .collect();
            (json!(rules), json!(unchecked))
        }
        Err(_) => (Value::Null, Value::Null),
    };
    // A lost Claim is how two sessions settle who holds an Issue, not a fault.
    let broken = matches!(&judged, Err(none) if none.cause != Cause::Unmapped);
    let sound = damage.none() && problems.is_empty() && !broken;
    let fitting = matches!(&judged, Ok((_, by_rule)) if by_rule.is_empty());
    let healthy = sound && (fitting || !strict);
    // A damaged store has every backup listed instead.
    let standing = (damage.none()).then(|| standing.against(damage.log()));
    let data = json!({
        "healthy": healthy,
        "damaged": damage.records_json(),
        "file_faults": damage.faults(),
        "store_checked": damage.store_checked,
        "backups": damage.backups_json(),
        "newest_backup": standing.as_ref().map(Standing::newest_json),
        "kept_backups": standing.as_ref().map(Standing::kept_json),
        "scheme": scheme,
        "lost_claims": lost.iter().map(entry).collect::<Vec<_>>(),
        "problems": problems.iter().map(entry).collect::<Vec<_>>(),
        "violations": violations,
        "unchecked": unchecked,
        "not_checked": judged.as_ref().err().map(|none| &none.why),
    });

    let mut text = String::new();
    damage.write(&mut text);
    if let Some(fault) = &fault {
        let _ = writeln!(
            text,
            "the Scheme cannot be read, so every command that reads it stops:\n  {fault}\n  \
             tm scheme check FILE judges a repair of it"
        );
    }
    if damage.none() && lost.is_empty() && problems.is_empty() {
        text.push_str("every logged operation applied\n");
    }
    for (title, rows) in [
        ("operations that did not apply", &problems),
        ("Claims another take, renewal or release won", &lost),
    ] {
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(text, "{title}:");
        for row in rows {
            let _ = writeln!(text, "  {} {}", row.op_id, printable(&row.reason));
        }
    }
    if let Some(standing) = &standing {
        standing.write(&mut text);
    }
    write_judged(&mut text, &judged, &damage);
    // The unapplied warning every other command gives is this report's own
    // subject; that it read the Snapshot, or that the Scheme changed, is not.
    let mut output = Output::new(text, data);
    output.unhealthy = !healthy;
    output.warnings.extend(here.snapshot);
    (output.warnings).extend(standing.and_then(|standing| standing.warning));
    (output.warnings).extend(
        here.warnings
            .into_iter()
            .filter(|w| crate::scheme_seen::is_notice(w)),
    );
    Ok(output)
}

fn by_rule(read: &RepoIssues) -> ByRule {
    let mut by_rule = ByRule::new();
    for issue in &read.issues {
        // Every Issue read is of one of these Projects.
        let Some((_, project)) = read.projects.iter().find(|(id, _)| *id == issue.project) else {
            continue;
        };
        for violation in &issue.violations {
            by_rule
                .entry((project.clone(), violation.clone()))
                .or_default()
                .push(issue.shown_key());
        }
    }
    by_rule
}
