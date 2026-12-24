//! Record import of a tm export's Findings (ADR 0024), once the Issues they
//! name exist: one `found` misses is added as its export's Actors and times
//! say, one matched as the same Finding gains the source in an operation of
//! its own, and a found one's state is compared three ways, as ADR 0013 compares
//! an Issue's fields. What else a Finding holds never changes.

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use tm_core::finding::{Finding, Set, State};
use tm_core::op::check_name;
use tm_core::{Actor, Change, ProjectId};
use uuid::Uuid;

use crate::import::{
    Conflict, Decision, Parsed, RecordOutcome, base, decide, refused, resolve, time,
};
use crate::import_record::{BySource, Kinds, Planned, by_source, drafter, sourced};
use crate::record::{ExportedFinding, TM_SOURCE, tm_source};
use crate::{Draft, Provenance, Store, StoreError, WallTime};

const KINDS: Kinds = ("add_finding", Some("finding_source"));

/// What an import did with one Finding a project line holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExportedFindingOutcome {
    pub line: usize,
    pub source: String,
    pub finding: Uuid,
    pub created: bool,
    /// Matched as the same Finding rather than by source.
    pub by_sameness: bool,
    /// Removed here by an undo, so nothing is written to it.
    pub removed: bool,
    pub batches: Vec<Uuid>,
    /// `created`, or `state` when it was set.
    pub written: Vec<String>,
    /// Its state, when both tm and the source changed it; tm's was kept.
    pub conflicts: Vec<Conflict>,
}

/// One Finding's writes as one batch, and what they do.
#[derive(PartialEq)]
struct FindingPlan {
    finding: Uuid,
    created: bool,
    by_sameness: bool,
    removed: bool,
    drafts: Vec<(Draft, Provenance)>,
    written: Vec<String>,
    conflicts: Vec<Conflict>,
}

impl Planned for FindingPlan {
    fn drafts(&self) -> &[(Draft, Provenance)] {
        &self.drafts
    }
}

enum Found {
    Source(Uuid),
    Same(Uuid),
    Removed(Uuid),
    None,
}

impl Store {
    /// Finds or adds each Finding `parsed`'s project lines hold; each one's
    /// writes are one batch, added to `written` for a later refusal to name.
    pub(crate) fn import_exported_findings(
        &mut self,
        parsed: &Parsed,
        (runner, now): (&Actor, WallTime),
        written: &mut Vec<Uuid>,
        records: &[RecordOutcome],
    ) -> Result<Vec<ExportedFindingOutcome>, StoreError> {
        let mut outcomes = Vec::new();
        for (line, project) in &parsed.projects {
            for record in &project.findings {
                let unique = unique_in(&project.findings, record);
                let outcome = self
                    .import_exported_finding(*line, (&project.key, record, unique), (runner, now))
                    .map_err(|cause| refused(*line, &record.source, cause, (written, records)))?;
                written.extend(&outcome.batches);
                outcomes.push(outcome);
            }
        }
        Ok(outcomes)
    }

    fn import_exported_finding(
        &mut self,
        line: usize,
        (project, record, unique): (&str, &ExportedFinding, bool),
        writer: (&Actor, WallTime),
    ) -> Result<ExportedFindingOutcome, StoreError> {
        let project = self.import_project(project)?;
        let new = Uuid::now_v7();
        let plan = |conn: &Connection| plan_finding(conn, (project, record, unique), new, writer);
        let planned = plan(&self.conn)?;
        let batches = self.write_planned(&planned, plan, ("finding", &record.source))?;
        Ok(ExportedFindingOutcome {
            line,
            source: record.source.clone(),
            finding: planned.finding,
            created: planned.created,
            by_sameness: planned.by_sameness,
            removed: planned.removed,
            batches,
            written: planned.written,
            conflicts: planned.conflicts,
        })
    }
}

/// Refuses a project line's Finding that cannot be imported, before anything
/// is written: a source that is no `tm:` id or is named twice, a name or
/// field a Finding may not hold, or a time that is none.
pub(crate) fn check_exported_findings(parsed: &Parsed, now: WallTime) -> Result<(), StoreError> {
    let mut sources = BTreeSet::new();
    for (line, project) in &parsed.projects {
        for record in &project.findings {
            let source = &record.source;
            let invalid = |reason: String| StoreError::InvalidExport {
                line: *line,
                reason: format!("Finding {source} {reason}"),
            };
            let id = source.strip_prefix(TM_SOURCE).map(Uuid::parse_str);
            let Some(Ok(id)) = id else {
                return Err(invalid("names no tm id".into()));
            };
            if !sources.insert(id) {
                return Err(invalid("is named twice".into()));
            }
            for (field, name) in [
                ("added_by", Some(&record.added_by)),
                ("added_for", record.added_for.as_ref()),
                ("settled_by", record.settled_by.as_ref()),
                ("settled_for", record.settled_for.as_ref()),
            ] {
                let Some(name) = name else { continue };
                check_name(field, name).map_err(|err| invalid(err.to_string()))?;
            }
            (record.finding.check())
                .and_then(|()| record.state.check())
                .map_err(|(field, reason)| invalid(format!("cannot be held: {field} {reason}")))?;
            for (field, at) in [
                ("added", Some(record.added.as_str())),
                ("settled", record.settled.as_deref()),
            ] {
                let at = time(field, at, now).map_err(|err| invalid(err.to_string()))?;
                crate::check_wall(at).map_err(|reason| invalid(format!("{field}: {reason}")))?;
            }
        }
    }
    Ok(())
}

/// Whether no other Finding on its project line is the same one.
fn unique_in(line: &[ExportedFinding], record: &ExportedFinding) -> bool {
    let same = record.finding.sameness();
    (line.iter())
        .filter(|other| other.finding.sameness() == same)
        .count()
        == 1
}

fn plan_finding(
    conn: &Connection,
    (project, record, unique): (ProjectId, &ExportedFinding, bool),
    new: Uuid,
    (runner, now): (&Actor, WallTime),
) -> Result<FindingPlan, StoreError> {
    let (id, created, by_sameness, removed) = match found(conn, project, record, unique)? {
        Found::Source(id) => (id, false, false, false),
        Found::Same(id) => (id, false, true, false),
        Found::Removed(id) => (id, false, false, true),
        Found::None => (new, true, false, false),
    };
    let mut plan = FindingPlan {
        finding: id,
        created,
        by_sameness,
        removed,
        drafts: Vec::new(),
        written: Vec::new(),
        conflicts: Vec::new(),
    };
    if removed {
        return Ok(plan);
    }
    let here = |issue: Uuid| resolve(conn, "issue", &tm_source(issue));
    let state = match record.state {
        State::Deferred { issue } => State::Deferred {
            issue: here(issue)?,
        },
        ref state => state.clone(),
    };
    let settler = (record.settled_by.as_deref()).map_or_else(
        || runner.clone(),
        |name| actor(name, record.settled_for.as_deref()),
    );
    let settled = time("settled", record.settled.as_deref(), now)?;
    let settle = |state: &State| {
        drafter((&settler, settled), project, id, &record.source)(crate::finding::set(
            state.clone(),
        ))
    };
    if created {
        let finding = Finding {
            issue: record.finding.issue.map(here).transpose()?,
            ..record.finding.clone()
        };
        let author = actor(&record.added_by, record.added_for.as_deref());
        let added = time("added", Some(&record.added), now)?;
        plan.drafts
            .push(drafter((&author, added), project, id, &record.source)(
                Change::AddFinding {
                    finding: Box::new(finding),
                },
            ));
        if state != State::Open {
            plan.drafts.push(settle(&state));
        }
        plan.written.push("created".into());
        return Ok(plan);
    }
    let held = crate::finding::read(conn, id)?.ok_or(StoreError::UnknownFinding(id))?;
    if held.project != project {
        return Err(StoreError::Invalid {
            field: "finding".into(),
            reason: format!("{} is a Finding in another Project here", record.source),
            valid: Vec::new(),
        });
    }
    if by_sameness {
        let source = drafter((runner, now), project, id, &record.source);
        plan.drafts.push(source(Change::FindingSource));
    }
    match decide(&state, base_state(conn, record, id)?.as_ref(), &held.state) {
        Decision::Keep => {}
        Decision::Write => {
            if state != held.state {
                plan.written.push("state".into());
            }
            plan.drafts.push(settle(&state));
        }
        Decision::Conflict => plan.conflicts.push(Conflict {
            field: "state".into(),
            tm: json!(held.state),
            source: json!(state),
            reason: None,
        }),
    }
    Ok(plan)
}

fn actor(name: &str, on_behalf_of: Option<&str>) -> Actor {
    on_behalf_of.map_or_else(|| Actor::human(name), |human| Actor::agent(name, human))
}

/// The state the last import of `record` gave Finding `id`: open when the
/// import added it and set none, and none for one it did not add.
fn base_state(
    conn: &Connection,
    record: &ExportedFinding,
    id: Uuid,
) -> Result<Option<State>, StoreError> {
    let last = base(conn, &record.source, Some(id), "state")?.remove(&(id, String::new()));
    if let Some(Change::SetFinding {
        set: Set::State(state),
    }) = last
    {
        return Ok(Some(state));
    }
    let (add, _) = KINDS;
    let added = sourced(conn, &record.source, (add, None))?.contains(&id);
    Ok(added.then_some(State::Open))
}

/// The live Finding `record` names by its source, as its own id or on an
/// earlier import's add or match; else one of the source's removed here, which is not
/// added again; else the live one that is the same in `project`, when it is
/// `unique` on its line and one Finding here is.
fn found(
    conn: &Connection,
    project: ProjectId,
    record: &ExportedFinding,
    unique: bool,
) -> Result<Found, StoreError> {
    let removed =
        |conn: &Connection, id| Ok(crate::finding::read(conn, id)?.map(|held| held.removed));
    match by_source(conn, &record.source, KINDS, removed)? {
        BySource::Live(id) => return Ok(Found::Source(id)),
        BySource::Gone(id) => return Ok(Found::Removed(id)),
        BySource::None => {}
    }
    if !unique {
        return Ok(Found::None);
    }
    let same = record.finding.sameness();
    let mut alike = crate::finding::live(conn, project)?;
    alike.retain(|held| held.finding.sameness() == same);
    match alike.as_slice() {
        [held] => Ok(Found::Same(held.id)),
        _ => Ok(Found::None),
    }
}
