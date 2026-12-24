//! Record import (ADR 0013): `issue` records written as ordinary, validated
//! writes, each operation naming its source. Pass one creates or updates each
//! Issue's fields and comments; pass two sets parents and Links once every
//! target exists. Each record is one batch per pass.
//!
//! A re-import compares each field three ways: what the last import from the
//! record's source wrote (the winner among the operations carrying it), the
//! record now, and tm now. A field changed only in the source is written; one
//! changed in tm keeps tm's value, and is a conflict if the source changed it
//! too.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::BufRead;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tm_core::op::{CHECK_DONE_FIELD, CHECK_TEXT_FIELD, CHECKS_FIELD, COMMENTS_FIELD};
use tm_core::scheme::{Category, FieldType, WAITING_ON};
use tm_core::{Actor, Change, Op, OpError, ProjectId, Scheme, link, snooze};
use uuid::Uuid;

use crate::apply::{Version, issue_project, uuid_from};
use crate::export::{FORMAT, VERSION, unreadable};
use crate::import_exported_findings::ExportedFindingOutcome;
use crate::import_list::{ListOutcome, place_of};
use crate::import_memory::MemoryOutcome;
use crate::read::{self, IssueView};
use crate::record::{
    CheckRecord, CommentRecord, ExportedFinding, IssueRecord, ListRecord, MemoryRecord, TM_SOURCE,
};
use crate::{Draft, Provenance, Store, StoreError, WallTime, Written};

/// Fields a record holds one value of, read from the Issue's own columns.
const SCALARS: [&str; 7] = [
    "type",
    "title",
    "description",
    "status",
    "priority",
    "assignee",
    "archived",
];

/// Fields an import writes that are compared elsewhere, or not by value.
const NOT_VALUES: [&str; 7] = [
    "parent",
    snooze::FIELD,
    link::FIELD,
    "comments",
    "claim",
    "shortlist",
    "shortlist_rank",
];

/// What an import did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordsImported {
    /// The keys of the Projects it created.
    pub projects: Vec<String>,
    /// Each Short-list the file names, as the import found or created it.
    pub shortlists: Vec<ListOutcome>,
    /// Each memory a project line holds, as the import found or created it.
    pub memories: Vec<MemoryOutcome>,
    /// Each Finding a project line holds, as the import found or added it.
    pub findings: Vec<ExportedFindingOutcome>,
    pub records: Vec<RecordOutcome>,
    /// False for a tm export whose header does not count what it holds, which
    /// may have been cut short.
    pub counted: bool,
}

/// What an import did with one record.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordOutcome {
    pub line: usize,
    pub source: String,
    pub issue: Uuid,
    pub created: bool,
    /// The batches it wrote, which a bare undo skips; `tm undo <batch>`
    /// reverts one.
    pub batches: Vec<Uuid>,
    /// Each field set, or `field/element` for a set member, a Link or a
    /// comment added.
    pub written: Vec<String>,
    /// Each set member or Link removed, or comment retracted, as
    /// `field/element`.
    pub removed: Vec<String>,
    /// Fields both tm and the source changed; tm's value was kept.
    pub conflicts: Vec<Conflict>,
    /// Comments whose words changed at the source, which are not rewritten.
    pub changed_comments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Conflict {
    pub field: String,
    pub tm: Value,
    pub source: Value,
    /// Why tm's value stands when it is not that tm changed it too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

/// A Project the file names, created when no Project holds its key, with
/// the Short-lists, memories and Findings it holds.
#[derive(Debug, Deserialize)]
pub(crate) struct ProjectLine {
    pub(crate) key: String,
    name: String,
    #[serde(default)]
    pub(crate) shortlists: Vec<ListRecord>,
    #[serde(default)]
    pub(crate) memories: Vec<MemoryRecord>,
    #[serde(default)]
    pub(crate) findings: Vec<ExportedFinding>,
}

/// A file's lines, each with its line number.
pub(crate) struct Parsed {
    pub(crate) projects: Vec<(usize, ProjectLine)>,
    pub(crate) issues: Vec<(usize, IssueRecord)>,
    /// As [`RecordsImported::counted`].
    pub(crate) counted: bool,
}

impl Parsed {
    pub(crate) const fn issues(issues: Vec<(usize, IssueRecord)>) -> Self {
        Self {
            projects: Vec::new(),
            issues,
            counted: true,
        }
    }
}

/// The writes one record needs in one pass, and what they mean.
#[derive(Debug, Default, PartialEq)]
struct Plan {
    drafts: Vec<(Draft, Provenance)>,
    written: Vec<String>,
    removed: Vec<String>,
    conflicts: Vec<Conflict>,
    changed_comments: Vec<String>,
}

impl Plan {
    fn push(&mut self, draft: Draft, source: &str, at: WallTime) {
        let provenance = Provenance {
            source: source.to_owned(),
            at,
        };
        self.drafts.push((draft, provenance));
    }

    /// Records a write as an addition or a removal.
    fn note(&mut self, name: String, added: bool) {
        if added {
            self.written.push(name);
        } else {
            self.removed.push(name);
        }
    }
}

/// Who and when a record's writes are: its `updated_by`, else for a new
/// Issue its reporter, else the runner; at its `updated`, else for a new
/// Issue its `created`, else now.
struct Writer {
    actor: Actor,
    at: WallTime,
}

impl Writer {
    fn of(
        record: &IssueRecord,
        created: bool,
        runner: &Actor,
        now: WallTime,
    ) -> Result<Self, StoreError> {
        let name = record
            .updated_by
            .as_deref()
            .or(record.reporter.as_deref().filter(|_| created));
        let fallback = if created {
            time("created", record.created.as_deref(), now)?
        } else {
            now
        };
        Ok(Self {
            actor: person(name, runner),
            at: time("updated", record.updated.as_deref(), fallback)?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Keep,
    Write,
    Conflict,
}

/// `source` is the record now, `base` what the last import wrote, `tm` the
/// Issue now. A source that moved to tm's value is still written, so the next
/// comparison starts from it. With no base, as for an Issue an import found
/// by its `tm:` id rather than created, any difference is a conflict, so
/// nothing tm wrote is overwritten.
pub(crate) fn decide<T: PartialEq>(source: &T, base: Option<&T>, tm: &T) -> Decision {
    match base {
        None if source == tm => Decision::Keep,
        Some(base) if source == base => Decision::Keep,
        Some(base) if tm == base || tm == source => Decision::Write,
        _ => Decision::Conflict,
    }
}

impl Store {
    /// Writes the `issue` records in `input` (ADR 0013), creating any Project
    /// a `project` line names that no Project holds. A tm export's header and
    /// operations are skipped, whatever their operation format. `runner` writes
    /// what a record names no person for.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidExport`] for a line that is not a record, and
    /// [`StoreError::RecordRefused`] for a record wrong on its own, before
    /// anything is written; `RecordRefused` too for a record a write refuses,
    /// after the records before it were written.
    pub fn import_records(
        &mut self,
        input: &mut dyn BufRead,
        runner: &Actor,
    ) -> Result<RecordsImported, StoreError> {
        let parsed = parse(input)?;
        self.write_records(&parsed, runner)
    }

    /// Writes records already parsed, as [`Store::import_records`] does.
    pub(crate) fn write_records(
        &mut self,
        parsed: &Parsed,
        runner: &Actor,
    ) -> Result<RecordsImported, StoreError> {
        for (line, record) in &parsed.issues {
            check_record(self.schemes.of_key(&self.conn, &record.project)?, record)
                .map_err(|cause| refused(*line, &record.source, cause, (&[], &[])))?;
        }
        crate::import_list::check_lists(parsed)?;
        crate::import_memory::check_memories(parsed)?;
        let (now, _) = self.now()?;
        crate::import_exported_findings::check_exported_findings(parsed, now)?;
        let (mut projects, mut project_batches) = (Vec::new(), Vec::new());
        for (line, project) in &parsed.projects {
            if self.project_by_key(&project.key)?.is_none() {
                let (_, op) = self
                    .create_project(runner, &project.key, &project.name)
                    .map_err(|cause| {
                        refused(*line, &project.key, cause, (&project_batches, &[]))
                    })?;
                projects.push(project.key.to_ascii_uppercase());
                project_batches.push(op.op_id);
            }
        }
        let shortlists = self.import_lists(parsed, runner, now, &mut project_batches)?;
        let memories = self.import_memories(parsed, runner, now, &mut project_batches)?;
        let mut records: Vec<RecordOutcome> = Vec::with_capacity(parsed.issues.len());
        let mut cleared = Vec::new();
        for (line, record) in &parsed.issues {
            let (mut outcome, left) =
                self.import_fields(*line, record, runner, now)
                    .map_err(|cause| {
                        refused(*line, &record.source, cause, (&project_batches, &records))
                    })?;
            // Straight after its own fields, so no later refusal leaves a
            // Check the source has done unticked.
            if let Err(cause) = self.import_new_ticks(record, &mut outcome, (runner, now)) {
                records.push(outcome);
                let done = (project_batches.as_slice(), records.as_slice());
                return Err(refused(*line, &record.source, cause, done));
            }
            cleared.extend(left.map(|list| (records.len(), list)));
            records.push(outcome);
        }
        // A Link one record still lists is kept when another drops it.
        let mut listed = BTreeSet::new();
        for (outcome, (line, record)) in records.iter().zip(&parsed.issues) {
            listed.extend(
                wanted_links(&self.conn, self.schemes.here(), record, outcome.issue).map_err(
                    |cause| refused(*line, &record.source, cause, (&project_batches, &records)),
                )?,
            );
        }
        // Every detachment first, so a parent or Link that moves between two
        // records never meets the cycle check half moved.
        for detach in [true, false] {
            for (index, (line, record)) in parsed.issues.iter().enumerate() {
                let outcome = &mut records[index];
                if let Err(cause) =
                    self.import_relations(record, outcome, &listed, detach, (runner, now))
                {
                    let done = (project_batches.as_slice(), records.as_slice());
                    return Err(refused(*line, &record.source, cause, done));
                }
            }
        }
        let mut shortlists = shortlists;
        self.import_places(
            parsed,
            (&mut records, &mut shortlists, &cleared),
            (runner, now),
            &mut project_batches,
        )?;
        for (index, (line, record)) in parsed.issues.iter().enumerate() {
            if let Err(cause) = self.import_snooze(record, &mut records[index], (runner, now)) {
                let done = (project_batches.as_slice(), records.as_slice());
                return Err(refused(*line, &record.source, cause, done));
            }
        }
        let findings =
            self.import_exported_findings(parsed, (runner, now), &mut project_batches, &records)?;
        Ok(RecordsImported {
            projects,
            shortlists,
            memories,
            findings,
            records,
            counted: parsed.counted,
        })
    }

    /// Pass one: the Issue's fields, sets and comments, with the list its
    /// finish took it off.
    fn import_fields(
        &mut self,
        line: usize,
        record: &IssueRecord,
        runner: &Actor,
        now: WallTime,
    ) -> Result<(RecordOutcome, Option<Uuid>), StoreError> {
        let new = Uuid::now_v7();
        let schemes = self.schemes.clone();
        let plan = |conn: &Connection| -> Result<(Uuid, bool, Plan), StoreError> {
            if let Some(issue) = find(conn, &record.source)? {
                let scheme = schemes.of_issue(conn, issue)?;
                let plan = update_plan(conn, scheme, record, issue, runner, now)?;
                return Ok((issue, false, plan));
            }
            let scheme = schemes.of_key(conn, &record.project)?;
            Ok((
                new,
                true,
                create_plan(conn, scheme, record, new, runner, now)?,
            ))
        };
        let (issue, created, mut planned) = plan(&self.conn)?;
        // Read inside the write, so another writer's move is not taken for
        // the finish's.
        let held = Cell::new(None);
        let ops = self
            .write_plan(&planned, issue, |conn| {
                held.set(place_of(conn, issue)?);
                plan(conn).map(|(again, _, plan)| (again == issue).then_some(plan))
            })
            .map_err(|cause| {
                if created {
                    cause.sourced(issue, &record.source)
                } else {
                    cause
                }
            })?;
        let cleared = held.get().filter(|_| {
            ops.iter().any(|op| {
                op.subject == issue
                    && matches!(op.change(), Ok(Change::SetField { field, .. }) if field == "shortlist")
            })
        });
        if cleared.is_some() {
            planned.removed.push("shortlist".into());
        }
        let outcome = RecordOutcome {
            line,
            source: record.source.clone(),
            issue,
            created,
            batches: ops.first().map(|op| op.op_id).into_iter().collect(),
            written: planned.written,
            removed: planned.removed,
            conflicts: planned.conflicts,
            changed_comments: planned.changed_comments,
        };
        Ok((outcome, cleared))
    }

    /// The ticks of the Checks pass one added done, which had no id before.
    fn import_new_ticks(
        &mut self,
        record: &IssueRecord,
        outcome: &mut RecordOutcome,
        (runner, now): (&Actor, WallTime),
    ) -> Result<(), StoreError> {
        if !record.checks.iter().any(|check| check.done) {
            return Ok(());
        }
        let (issue, created) = (outcome.issue, outcome.created);
        let plan = |conn: &Connection| {
            let writer = Writer::of(record, created, runner, now)?;
            let project = issue_project(conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
            let mut plan = Plan::default();
            new_checks_ticked(conn, record, (project, issue), &writer, &mut plan)?;
            Ok(plan)
        };
        let planned = plan(&self.conn)?;
        let ops = self.write_plan(&planned, issue, |conn| plan(conn).map(Some))?;
        outcome.batches.extend(ops.first().map(|op| op.op_id));
        outcome.written.extend(planned.written);
        Ok(())
    }

    fn import_snooze(
        &mut self,
        record: &IssueRecord,
        outcome: &mut RecordOutcome,
        (runner, now): (&Actor, WallTime),
    ) -> Result<(), StoreError> {
        let (issue, created) = (outcome.issue, outcome.created);
        let schemes = self.schemes.clone();
        let plan = |conn: &Connection| {
            let writer = Writer::of(record, created, runner, now)?;
            let scheme = schemes.of_issue(conn, issue)?;
            snooze_plan(conn, scheme, record, issue, &writer)
        };
        let planned = plan(&self.conn)?;
        let ops = self.write_plan(&planned, issue, |conn| plan(conn).map(Some))?;
        outcome.batches.extend(ops.first().map(|op| op.op_id));
        outcome.written.extend(planned.written);
        outcome.conflicts.extend(planned.conflicts);
        Ok(())
    }

    /// Pass two: the Issue's parent and Links, whose targets now exist; only
    /// what they lose when `detach`.
    fn import_relations(
        &mut self,
        record: &IssueRecord,
        outcome: &mut RecordOutcome,
        listed: &BTreeSet<(Uuid, String)>,
        detach: bool,
        (runner, now): (&Actor, WallTime),
    ) -> Result<(), StoreError> {
        let (issue, created) = (outcome.issue, outcome.created);
        let schemes = self.schemes.clone();
        let plan = |conn: &Connection| {
            let writer = Writer::of(record, created, runner, now)?;
            let target = Relations {
                issue,
                listed,
                detach,
            };
            relations_plan(
                conn,
                schemes.of_issue(conn, issue)?,
                record,
                &target,
                &writer,
            )
        };
        let planned = plan(&self.conn)?;
        let ops = self.write_plan(&planned, issue, |conn| plan(conn).map(Some))?;
        outcome.batches.extend(ops.first().map(|op| op.op_id));
        outcome.written.extend(planned.written);
        outcome.removed.extend(planned.removed);
        outcome.conflicts.extend(planned.conflicts);
        Ok(())
    }

    /// Writes a plan as one batch, once the same plan comes out of the write
    /// transaction, so a write made between reading and writing is never
    /// overwritten; returns the batch's operations, the first naming it.
    fn write_plan(
        &mut self,
        planned: &Plan,
        issue: Uuid,
        again: impl Fn(&Connection) -> Result<Option<Plan>, StoreError>,
    ) -> Result<Vec<Op>, StoreError> {
        if planned.drafts.is_empty() {
            return Ok(Vec::new());
        }
        let drafts = crate::imported(planned.drafts.clone())?;
        let guard = |tx: &rusqlite::Transaction<'_>, _| {
            if again(tx)?.as_ref() == Some(planned) {
                Ok(Vec::new())
            } else {
                Err(StoreError::ImportChanged(issue.into()))
            }
        };
        // An imported draft is never judged against a Claim.
        self.append_with(drafts, guard).map(Written::unpassed)
    }
}

/// `done` is the Projects' batches and the records' outcomes written so far.
/// An Issue the import created is named by its record, so a refusal reads the
/// same whether the import ran or was a dry run.
pub(crate) fn refused(
    line: usize,
    record: &str,
    cause: StoreError,
    (projects, records): (&[Uuid], &[RecordOutcome]),
) -> StoreError {
    let cause = records
        .iter()
        .filter(|outcome| outcome.created)
        .fold(cause, |cause, outcome| {
            cause.sourced(outcome.issue, &outcome.source)
        });
    let records = records.iter().flat_map(|outcome| outcome.batches.iter());
    // A place batch is both a list's and each record's it placed.
    let mut seen = HashSet::new();
    StoreError::RecordRefused {
        line,
        record: record.to_owned(),
        cause: Box::new(cause),
        written: projects
            .iter()
            .chain(records)
            .copied()
            .filter(|batch| seen.insert(*batch))
            .collect(),
    }
}

/// What a refused import leaves written, for its message, and the file's fix
/// unless what `cause` names is in the store.
pub(crate) fn kept(cause: &StoreError, written: &[Uuid]) -> String {
    let then = match cause {
        StoreError::Busy(_)
        | StoreError::Sqlite(_)
        | StoreError::Corrupt(_)
        | StoreError::Op(OpError::Unknown(_)) => "",
        _ => "; fix the line and import the file again",
    };
    if written.is_empty() {
        format!("nothing was written{then}")
    } else {
        let batches: Vec<String> = written.iter().map(Uuid::to_string).collect();
        format!(
            "batches {} were written before it and stay{then}",
            batches.join(", ")
        )
    }
}

/// The records in `input`, each checked as one before anything is written.
fn parse(input: &mut dyn BufRead) -> Result<Parsed, StoreError> {
    let invalid = |line: usize, reason: String| StoreError::InvalidExport { line, reason };
    let mut parsed = Parsed {
        projects: Vec::new(),
        issues: Vec::new(),
        counted: true,
    };
    let mut sources: HashMap<String, usize> = HashMap::new();
    let mut ops: u64 = 0;
    let mut counted = None;
    for (index, text) in input.lines().enumerate() {
        let line = index + 1;
        let text = text.map_err(StoreError::Io)?;
        if text.trim().is_empty() {
            continue;
        }
        let mut value: Value =
            serde_json::from_str(&text).map_err(|err| invalid(line, unreadable(&err)))?;
        let kind = value
            .as_object_mut()
            .and_then(|object| object.remove("_type"))
            .and_then(|kind| kind.as_str().map(str::to_owned))
            .ok_or_else(|| invalid(line, "the line has no _type".into()))?;
        let unfit = |err: serde_json::Error| invalid(line, unreadable(&err));
        match kind.as_str() {
            "header" if line == 1 => {
                let (format, version) = (value["format"].as_str(), value["version"].as_u64());
                if format != Some(FORMAT) || version != Some(u64::from(VERSION)) {
                    return Err(invalid(
                        line,
                        format!("this is not a {FORMAT} version {VERSION} file"),
                    ));
                }
                counted = (value["ops"].as_u64()).zip(value["issues"].as_u64());
                parsed.counted = counted.is_some();
            }
            "header" => return Err(invalid(line, "a header after the first line".into())),
            // Another operation format's lines need not parse as this one's.
            "op" => ops += 1,
            "project" => {
                let project: ProjectLine = serde_json::from_value(value).map_err(unfit)?;
                parsed.projects.push((line, project));
            }
            "issue" => {
                let record: IssueRecord = serde_json::from_value(value).map_err(unfit)?;
                if record.source.trim().is_empty() {
                    return Err(invalid(line, "the record's source is blank".into()));
                }
                if let Some(first) = sources.insert(record.source.clone(), line) {
                    return Err(invalid(
                        line,
                        format!("source {} is also line {first}'s", record.source),
                    ));
                }
                if let Some(id) = repeated_comment(&record) {
                    return Err(invalid(line, format!("comment id {id} appears twice")));
                }
                if let Some(id) = repeated_check(&record) {
                    return Err(invalid(line, format!("Check id {id} appears twice")));
                }
                if record.checks.iter().any(|check| check.id.trim().is_empty()) {
                    return Err(invalid(line, "a Check's id is blank".into()));
                }
                if let Some(check) = record
                    .checks
                    .iter()
                    .find(|check| check.text.trim().is_empty())
                {
                    return Err(invalid(line, format!("Check {}'s text is blank", check.id)));
                }
                parsed.issues.push((line, record));
            }
            other => return Err(invalid(line, format!("{other:?} is not a record type"))),
        }
    }
    let held = (ops, u64::try_from(parsed.issues.len()).unwrap_or(u64::MAX));
    if let Some(said) = counted.filter(|said| *said != held) {
        let reason = format!(
            "the header says {} operations and {} Issues, and the file holds {} and {}; it was cut short or edited, and without its header line it imports as it is",
            said.0, said.1, held.0, held.1
        );
        return Err(invalid(1, reason));
    }
    Ok(parsed)
}

/// A comment id the record gives twice, which a re-import could not tell
/// apart.
pub(crate) fn repeated_comment(record: &IssueRecord) -> Option<&str> {
    let mut ids = HashSet::new();
    record
        .comments
        .iter()
        .find(|comment| !ids.insert(&comment.id))
        .map(|comment| comment.id.as_str())
}

/// A Check id the record gives twice, which a re-import could not tell apart;
/// in any tm export, where a uuid names one Check, however it is spelled.
pub(crate) fn repeated_check(record: &IssueRecord) -> Option<&str> {
    let own = record.source.starts_with(TM_SOURCE);
    let mut ids = HashSet::new();
    record
        .checks
        .iter()
        .find(|check| {
            let id = match Uuid::parse_str(&check.id) {
                Ok(id) if own => id.to_string(),
                _ => check.id.clone(),
            };
            !ids.insert(id)
        })
        .map(|check| check.id.as_str())
}

/// What a record gets wrong on its own, refused before anything is written.
fn check_record(scheme: &Scheme, record: &IssueRecord) -> Result<(), StoreError> {
    if let (Some(_), Some(issue_type), Some(status)) =
        (&record.snooze, &record.issue_type, &record.status)
        && scheme
            .category(issue_type, status)
            .is_some_and(|category| category != Category::Todo)
    {
        return Err(crate::snooze::not_todo(status));
    }
    if let Some(text) = &record.snooze
        && snooze::Snooze::parse(text).is_none()
    {
        return Err(StoreError::Invalid {
            field: snooze::FIELD.into(),
            reason: "is neither an RFC 3339 time nor activity".into(),
            valid: Vec::new(),
        });
    }
    for (name, value) in &record.fields {
        let invalid = |reason: &str| StoreError::Invalid {
            field: name.clone(),
            reason: reason.to_owned(),
            valid: Vec::new(),
        };
        if scheme.field(name).is_some_and(|def| def.builtin) {
            return Err(invalid("is a built-in field, written outside `fields`"));
        }
        if name == WAITING_ON {
            return Err(invalid(
                "is set with its question by tm ask, not by an import",
            ));
        }
        let strings = value
            .as_array()
            .is_some_and(|elems| elems.iter().all(Value::is_string));
        if is_set(scheme, name) && !value.is_null() && !strings {
            return Err(invalid(
                "holds several values, written as a list of strings",
            ));
        }
        if scheme.is_reference(name) && !value.is_null() && !value.is_string() {
            return Err(invalid("names an Issue, written as its source, Key or id"));
        }
        // A tm export writes every reference as its target's source, so
        // anything else is text the field held before it became one.
        if let Some(text) = value.as_str()
            && scheme.is_reference(name)
            && let Some(id) = record.source.strip_prefix(TM_SOURCE)
            && !text.starts_with(TM_SOURCE)
        {
            let issue = record.key.as_deref().unwrap_or(id);
            return Err(invalid(&format!(
                "holds {text} as text, not as an Issue reference; clear it in the \
                 Workspace it came from with tm edit {issue} --unset {name} and export again"
            )));
        }
    }
    for field in set_fields(scheme, record) {
        wanted_set(scheme, record, &field)?;
    }
    for record_link in &record.links {
        link_def(scheme, &record_link.link_type)?;
    }
    Ok(())
}

fn link_def<'s>(scheme: &'s Scheme, link_type: &str) -> Result<link::Named<'s>, StoreError> {
    scheme
        .link_type(link_type)
        .ok_or_else(|| StoreError::Invalid {
            field: link::FIELD.into(),
            reason: format!(
                "{link_type:?} is not a Link type here; define it under \
             [link_types.{link_type}] in the Workspace's Scheme file"
            ),
            valid: scheme
                .link_types()
                .iter()
                .map(|def| def.id.to_owned())
                .collect(),
        })
}

/// The Issue whose `create` an import from `source` wrote.
fn created_by(conn: &Connection, source: &str) -> Result<Option<Uuid>, StoreError> {
    let created: Option<Vec<u8>> = conn
        .query_row(
            "SELECT issue_id FROM ops WHERE source = ?1 AND kind = 'create' ORDER BY seq LIMIT 1",
            [source],
            |row| row.get(0),
        )
        .optional()?;
    created.map(|id| uuid_from(&id)).transpose()
}

/// The Issue an import from `source` created; for a tm export's own source,
/// the Issue it names, which a re-import of an older export of this
/// Workspace finds without any source.
fn find(conn: &Connection, source: &str) -> Result<Option<Uuid>, StoreError> {
    if let Some(issue) = created_by(conn, source)? {
        return Ok(Some(issue));
    }
    match source.strip_prefix(TM_SOURCE).map(Uuid::parse_str) {
        Some(Ok(id)) if issue_project(conn, id)?.is_some() => Ok(Some(id)),
        _ => Ok(None),
    }
}

/// The Issue a reference names: as a source, then a Key, then an Issue id.
pub(crate) fn resolve(conn: &Connection, field: &str, reference: &str) -> Result<Uuid, StoreError> {
    if let Some(issue) = find(conn, reference)? {
        return Ok(issue);
    }
    let upper = reference.to_ascii_uppercase();
    if let Some((prefix, number)) = tm_core::project::parse_issue_key(&upper)
        && let Some(project) = crate::project::key_holder(conn, prefix)?
        && let Some(issue) = crate::project::issue_by_number(conn, project, number)?
    {
        return Ok(issue);
    }
    match Uuid::parse_str(reference) {
        Ok(id) if issue_project(conn, id)?.is_some() => Ok(id),
        _ => Err(StoreError::Invalid {
            field: field.to_owned(),
            reason: format!("{reference} names no Issue"),
            valid: Vec::new(),
        }),
    }
}

/// A record's time, or `fallback` when it has none.
pub(crate) fn time(
    field: &str,
    at: Option<&str>,
    fallback: WallTime,
) -> Result<WallTime, StoreError> {
    let Some(at) = at else { return Ok(fallback) };
    let instant: jiff::Timestamp = at.parse().map_err(|err| StoreError::Invalid {
        field: field.to_owned(),
        reason: format!("{at:?} is not an RFC 3339 time: {err}"),
        valid: Vec::new(),
    })?;
    Ok(WallTime {
        utc_ms: instant.as_millisecond(),
        offset_min: 0,
    })
}

fn person(name: Option<&str>, runner: &Actor) -> Actor {
    name.map_or_else(|| runner.clone(), Actor::human)
}

fn comment_actor(comment: &CommentRecord) -> Actor {
    comment.on_behalf_of.as_deref().map_or_else(
        || Actor::human(&comment.actor),
        |human| Actor::agent(&comment.actor, human),
    )
}

fn comment_source(record: &IssueRecord, comment: &CommentRecord) -> String {
    format!("{}#{}", record.source, comment.id)
}

/// The value a record gives a single-valued field, as [`normal`] reads it.
fn wanted(record: &IssueRecord, field: &str) -> Value {
    let text = |value: &Option<String>| value.clone().map_or(Value::Null, Value::String);
    let value = match field {
        "type" => text(&record.issue_type),
        "title" => text(&record.title),
        "description" => text(&record.description),
        "status" => text(&record.status),
        "priority" => text(&record.priority),
        "assignee" => text(&record.assignee),
        "archived" => Value::Bool(record.archived),
        snooze::FIELD => text(&record.snooze),
        other => record.fields.get(other).cloned().unwrap_or(Value::Null),
    };
    normal(field, value)
}

/// A field's value as an Issue reads it: unset priority as `none`, unset
/// archived as false, and a whole number as an integer, however written.
#[allow(clippy::cast_possible_truncation)]
fn normal(field: &str, value: Value) -> Value {
    match (field, value) {
        ("priority", Value::Null) => json!("none"),
        ("archived", Value::Null) => json!(false),
        (snooze::FIELD, Value::String(text)) => {
            Value::String(snooze::Snooze::parse(&text).map_or(text, |snooze| snooze.to_string()))
        }
        (_, Value::Number(number)) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() <= 9_007_199_254_740_992.0 => {
                json!(float as i64)
            }
            _ => Value::Number(number),
        },
        (_, value) => value,
    }
}

fn is_set(scheme: &Scheme, field: &str) -> bool {
    field == "labels"
        || scheme
            .field(field)
            .is_some_and(|def| def.field_type.is_multi())
}

/// A reference the record gives a target, written in pass two since the
/// target may not exist yet; clearing one stays in pass one, beside a type
/// change that may require it gone.
fn in_pass_two(scheme: &Scheme, record: &IssueRecord, field: &str) -> bool {
    scheme.is_reference(field)
        && record
            .fields
            .get(field)
            .is_some_and(|value| !value.is_null())
}

/// The single-valued fields pass one writes: the built-in ones, then the
/// record's Scheme fields that are neither sets nor written in pass two.
fn single_fields(scheme: &Scheme, record: &IssueRecord) -> Vec<String> {
    let custom = record
        .fields
        .keys()
        .filter(|field| !is_set(scheme, field) && !in_pass_two(scheme, record, field));
    SCALARS
        .iter()
        .map(|field| (*field).to_owned())
        .chain(custom.cloned())
        .collect()
}

fn set_fields(scheme: &Scheme, record: &IssueRecord) -> Vec<String> {
    let custom = record.fields.keys().filter(|field| is_set(scheme, field));
    std::iter::once("labels".to_owned())
        .chain(custom.cloned())
        .collect()
}

/// The elements a record gives a set field, keyed as the store keys them,
/// each with the spelling to write; two spellings of one label are refused.
fn wanted_set(
    scheme: &Scheme,
    record: &IssueRecord,
    field: &str,
) -> Result<BTreeMap<String, String>, StoreError> {
    let elems: Vec<String> = if field == "labels" {
        record.labels.clone()
    } else {
        record
            .fields
            .get(field)
            .and_then(Value::as_array)
            .map_or_default(|elems| {
                elems
                    .iter()
                    .filter_map(|elem| elem.as_str().map(str::to_owned))
                    .collect()
            })
    };
    let labels = field == "labels"
        || scheme
            .field(field)
            .is_some_and(|def| def.field_type == FieldType::Labels);
    let mut set = BTreeMap::new();
    for elem in elems {
        let key = if labels {
            elem.trim().to_lowercase()
        } else {
            elem.clone()
        };
        if let Some(first) = set.insert(key, elem.clone()) {
            return Err(StoreError::Invalid {
                field: field.to_owned(),
                reason: format!("lists {first:?} and {elem:?}, which are one element"),
                valid: Vec::new(),
            });
        }
    }
    Ok(set)
}

fn set(field: &str, value: Value) -> Change {
    Change::SetField {
        field: field.to_owned(),
        label: String::new(),
        value,
        value_label: None,
    }
}

fn member(field: &str, elem: &str, present: bool) -> Change {
    let (field, label, elem) = (field.to_owned(), String::new(), elem.to_owned());
    if present {
        Change::Add {
            field,
            label,
            elem,
            elem_label: None,
        }
    } else {
        Change::Remove {
            field,
            label,
            elem,
            elem_label: None,
        }
    }
}

/// What the last import from `source` wrote to each `(Issue, element)` of
/// `field`, folded by the merge rule in replay order; a single value's
/// element is empty.
pub(crate) fn base(
    conn: &Connection,
    source: &str,
    issue: Option<Uuid>,
    field: &str,
) -> Result<HashMap<(Uuid, String), Change>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT issue_id, coalesce(elem, ''), hlc, replica_id, op_id, base_seq, server_seq,
                server_received_ms, payload
         FROM ops
         WHERE source = ?1 AND field = ?2 AND (?3 IS NULL OR issue_id = ?3)
           AND op_id NOT IN (SELECT op_id FROM unapplied)
         ORDER BY server_seq IS NULL, server_seq, hlc, replica_id, op_id",
    )?;
    let issue = issue.map(|id| id.as_bytes().to_vec());
    let mut rows = stmt.query(params![source, field, issue])?;
    let mut winners: HashMap<(Uuid, String), (Version, Change)> = HashMap::new();
    while let Some(row) = rows.next()? {
        let key = (uuid_from(&row.get::<_, Vec<u8>>(0)?)?, row.get(1)?);
        let version = Version::from_row(row, 2)?;
        let payload: String = row.get(8)?;
        let change: Change = crate::logged("a logged payload", &payload)?;
        if winners
            .get(&key)
            .is_none_or(|(best, _)| version.beats(best))
        {
            winners.insert(key, (version, change));
        }
    }
    Ok(winners
        .into_iter()
        .map(|(key, (_, change))| (key, change))
        .collect())
}

/// What an import last wrote to a single value; with none, unset, or for an
/// adopted Issue, no base at all.
fn base_value(base: &HashMap<(Uuid, String), Change>, issue: Uuid, adopted: bool) -> Option<Value> {
    match base.get(&(issue, String::new())) {
        Some(Change::SetField { value, .. }) => Some(value.clone()),
        _ if adopted => None,
        _ => Some(Value::Null),
    }
}

/// Whether an import last added an element; with no write, absent, or for an
/// adopted Issue, no base at all.
fn base_member(
    base: &HashMap<(Uuid, String), Change>,
    key: &(Uuid, String),
    adopted: bool,
) -> Option<bool> {
    match base.get(key) {
        Some(change) => Some(matches!(
            change,
            Change::Add { .. } | Change::Link { present: true, .. }
        )),
        None if adopted => None,
        None => Some(false),
    }
}

/// Whether the record's Issue is one this import's source did not create,
/// found instead by its `tm:` id.
pub(crate) fn adopted(conn: &Connection, source: &str, issue: Uuid) -> Result<bool, StoreError> {
    Ok(created_by(conn, source)? != Some(issue))
}

fn view(conn: &Connection, scheme: &Scheme, issue: Uuid) -> Result<IssueView, StoreError> {
    read::issues_under(conn, scheme, &[issue])?
        .pop()
        .ok_or(StoreError::UnknownIssue(issue))
}

/// Every field an import from `source` has written on `issue`.
fn imported_fields(
    conn: &Connection,
    source: &str,
    issue: Uuid,
) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT field FROM ops
         WHERE source = ?1 AND issue_id = ?2 AND field IS NOT NULL ORDER BY field",
    )?;
    let rows = stmt.query_map(params![source, issue.as_bytes()], |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The Issue as the record has it, with its comments.
fn create_plan(
    conn: &Connection,
    scheme: &Scheme,
    record: &IssueRecord,
    issue: Uuid,
    runner: &Actor,
    now: WallTime,
) -> Result<Plan, StoreError> {
    let project = crate::project::key_holder(conn, &record.project.to_ascii_uppercase())?
        .ok_or_else(|| StoreError::Invalid {
            field: "project".into(),
            reason: format!("no Project holds key {}", record.project),
            valid: Vec::new(),
        })?;
    let created = time("created", record.created.as_deref(), now)?;
    let writer = Writer::of(record, true, runner, now)?;
    let draft = |actor: &Actor, change| Draft {
        actor: actor.clone(),
        project,
        subject: issue,
        change,
    };
    let source = record.source.as_str();
    let mut plan = Plan::default();
    let reporter = person(record.reporter.as_deref(), runner);
    plan.push(draft(&reporter, Change::Create), source, created);
    for field in single_fields(scheme, record) {
        let value = wanted(record, &field);
        if value != normal(&field, Value::Null) {
            plan.push(draft(&writer.actor, set(&field, value)), source, writer.at);
            plan.written.push(field);
        }
    }
    for field in set_fields(scheme, record) {
        for (key, elem) in wanted_set(scheme, record, &field)? {
            let change = member(&field, &elem, true);
            plan.push(draft(&writer.actor, change), source, writer.at);
            plan.written.push(format!("{field}/{key}"));
        }
    }
    comments_plan(conn, record, (project, issue), writer.at, now, &mut plan)?;
    checks_plan(conn, record, (project, issue), &writer, now, &mut plan)?;
    Ok(plan)
}

/// One single-valued field compared three ways, `base` as an import last
/// wrote it.
fn single_plan(
    record: &IssueRecord,
    current: &IssueView,
    (field, base): (String, Option<Value>),
    writer: &Writer,
    plan: &mut Plan,
) {
    let wanted = wanted(record, &field);
    let base = base.map(|value| normal(&field, value));
    let tm = normal(
        &field,
        current.fields.get(&field).cloned().unwrap_or(Value::Null),
    );
    match decide(&wanted, base.as_ref(), &tm) {
        Decision::Keep => {}
        Decision::Write => {
            let draft = Draft {
                actor: writer.actor.clone(),
                project: current.project,
                subject: current.id,
                change: set(&field, wanted),
            };
            plan.push(draft, &record.source, writer.at);
            plan.written.push(field);
        }
        Decision::Conflict => plan.conflicts.push(Conflict {
            field,
            tm,
            source: wanted,
            reason: None,
        }),
    }
}

/// The Issue's snooze compared three ways, once everything else the import
/// writes on it is written, since that is activity. A record that never gave
/// one leaves tm's alone, and an Issue tm has taken out of todo takes none.
fn snooze_plan(
    conn: &Connection,
    scheme: &Scheme,
    record: &IssueRecord,
    issue: Uuid,
    writer: &Writer,
) -> Result<Plan, StoreError> {
    let mut plan = Plan::default();
    let base = base(conn, &record.source, Some(issue), snooze::FIELD)?;
    if record.snooze.is_none() && base.is_empty() {
        return Ok(plan);
    }
    let mut current = view(conn, scheme, issue)?;
    let mut base = base_value(&base, issue, adopted(conn, &record.source, issue)?);
    // The record says its snooze still holds, so what imports wrote since it
    // was set does not end it.
    let activity = json!(snooze::Snooze::Activity.to_string());
    if wanted(record, snooze::FIELD) == activity && crate::snooze::ended_by_import(conn, issue)? {
        current.fields.remove(snooze::FIELD);
        base = Some(Value::Null);
    }
    single_plan(
        record,
        &current,
        (snooze::FIELD.to_owned(), base),
        writer,
        &mut plan,
    );
    if record.snooze.is_some() && !current.in_todo() && !plan.written.is_empty() {
        plan = Plan::default();
        plan.conflicts.push(Conflict {
            field: snooze::FIELD.to_owned(),
            tm: Value::Null,
            source: wanted(record, snooze::FIELD),
            reason: Some("only todo work is snoozed"),
        });
    }
    Ok(plan)
}

/// The Issue's fields, sets and comments compared three ways.
fn update_plan(
    conn: &Connection,
    scheme: &Scheme,
    record: &IssueRecord,
    issue: Uuid,
    runner: &Actor,
    now: WallTime,
) -> Result<Plan, StoreError> {
    let current = view(conn, scheme, issue)?;
    let project = current.project;
    let writer = Writer::of(record, false, runner, now)?;
    let source = record.source.as_str();
    let adopted = adopted(conn, source, issue)?;
    let draft = |change| Draft {
        actor: writer.actor.clone(),
        project,
        subject: issue,
        change,
    };
    let mut plan = Plan::default();

    // A field the record dropped still compares, as unset.
    let mut singles = single_fields(scheme, record);
    let mut sets = set_fields(scheme, record);
    for field in imported_fields(conn, source, issue)? {
        let list = if is_set(scheme, &field) {
            &mut sets
        } else {
            &mut singles
        };
        if !list.contains(&field)
            && !NOT_VALUES.contains(&field.as_str())
            && !in_pass_two(scheme, record, &field)
        {
            list.push(field);
        }
    }

    for field in singles {
        let base = base(conn, source, Some(issue), &field)?;
        let base = base_value(&base, issue, adopted);
        single_plan(record, &current, (field, base), &writer, &mut plan);
    }

    for field in sets {
        let wanted = wanted_set(scheme, record, &field)?;
        let base = base(conn, source, Some(issue), &field)?;
        let tm: BTreeSet<&String> = current
            .sets
            .get(&field)
            .map_or_default(|set| set.keys().collect());
        // tm's own members too, so an adopted Issue reports what tm added.
        let keys: BTreeSet<String> = wanted
            .keys()
            .cloned()
            .chain(base.keys().map(|(_, elem)| elem.clone()))
            .chain(tm.iter().map(|elem| (*elem).clone()))
            .collect();
        for key in keys {
            let want = wanted.contains_key(&key);
            let had = base_member(&base, &(issue, key.clone()), adopted);
            let has = tm.contains(&key);
            let name = format!("{field}/{key}");
            match decide(&want, had.as_ref(), &has) {
                Decision::Keep => {}
                Decision::Write => {
                    let elem = wanted.get(&key).unwrap_or(&key);
                    plan.push(draft(member(&field, elem, want)), source, writer.at);
                    plan.note(name, want);
                }
                Decision::Conflict => plan.conflicts.push(Conflict {
                    field: name,
                    tm: json!(has),
                    source: json!(want),
                    reason: None,
                }),
            }
        }
    }

    comments_plan(conn, record, (project, issue), writer.at, now, &mut plan)?;
    checks_plan(conn, record, (project, issue), &writer, now, &mut plan)?;
    Ok(plan)
}

/// A Check new at the source is added, and ticked in pass two once it has
/// an id; a held one's text and done are compared three ways, as fields are;
/// one gone from the source is removed at `now`, and one the import removed
/// that is back is restored, unless tm removed or restored it since.
fn checks_plan(
    conn: &Connection,
    record: &IssueRecord,
    (project, issue): (ProjectId, Uuid),
    writer: &Writer,
    now: WallTime,
    plan: &mut Plan,
) -> Result<(), StoreError> {
    let draft = |change| Draft {
        actor: writer.actor.clone(),
        project,
        subject: issue,
        change,
    };
    let mut held = BTreeSet::new();
    for check in &record.checks {
        let source = check_source(record, check);
        let name = format!("checks/{}", check.id);
        // Trimmed as tm check trims, so whitespace alone is no change.
        let text = check.text.trim().to_owned();
        let Some(here) = held_check(conn, record, issue, check, &source)? else {
            let change = Change::AddCheck { text };
            plan.push(draft(change), &source, writer.at);
            plan.written.push(name);
            continue;
        };
        held.insert(here.id);
        let elem = here.id.to_string();
        if here.removed {
            // Removed by the import and back at the source, it is restored and
            // compared as a held one; one tm removed stays.
            if deciding_source(conn, issue, CHECKS_FIELD, &elem)?.as_deref() != Some(&source) {
                continue;
            }
            let change = Change::RemoveCheck {
                check: here.id,
                removed: false,
            };
            plan.push(draft(change), &source, now);
            plan.written.push(name.clone());
        }
        let base_of = |field| -> Result<Option<Change>, StoreError> {
            Ok(base(conn, &source, Some(issue), field)?.remove(&(issue, elem.clone())))
        };
        let text_base = match base_of(CHECK_TEXT_FIELD)? {
            Some(Change::EditCheck { text, .. }) => Some(text),
            _ => here.added_text.clone(),
        };
        match decide(&text, text_base.as_ref(), &here.text) {
            Decision::Keep => {}
            Decision::Write => {
                let change = Change::EditCheck {
                    check: here.id,
                    text: text.clone(),
                };
                plan.push(draft(change), &source, writer.at);
                plan.written.push(format!("{name}/text"));
            }
            Decision::Conflict => plan.conflicts.push(Conflict {
                field: format!("{name}/text"),
                tm: json!(here.text),
                source: json!(text),
                reason: None,
            }),
        }
        let done_base = match base_of(CHECK_DONE_FIELD)? {
            Some(Change::TickCheck { done, .. }) => Some(done),
            _ => here.added_text.as_ref().map(|_| false),
        };
        match decide(&check.done, done_base.as_ref(), &here.done) {
            Decision::Keep => {}
            Decision::Write => {
                let change = Change::TickCheck {
                    check: here.id,
                    done: check.done,
                };
                plan.push(draft(change), &source, writer.at);
                plan.written.push(format!("{name}/done"));
            }
            Decision::Conflict => plan.conflicts.push(Conflict {
                field: format!("{name}/done"),
                tm: json!(here.done),
                source: json!(check.done),
                reason: None,
            }),
        }
    }
    gone_checks(conn, record, issue, &held, (draft, now), plan)
}

/// Removes each Check an import from `record` added that the record no
/// longer lists, unless tm removed or restored it since.
fn gone_checks(
    conn: &Connection,
    record: &IssueRecord,
    issue: Uuid,
    held: &BTreeSet<Uuid>,
    (draft, now): (impl Fn(Change) -> Draft, WallTime),
    plan: &mut Plan,
) -> Result<(), StoreError> {
    let prefix = format!("{}#check:", record.source);
    let added = {
        let mut stmt = conn.prepare_cached(
            "SELECT o.op_id, o.source, c.removed FROM ops o JOIN checks c ON c.op_id = o.op_id
             WHERE o.issue_id = ?1 AND o.kind = 'add_check'
               AND substr(o.source, 1, length(?2)) = ?2
             ORDER BY o.seq",
        )?;
        let rows = stmt.query_map(params![issue.as_bytes(), prefix], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (id, source, removed) in added {
        let id = uuid_from(&id)?;
        // Restored by tm since the import removed it, which stands.
        let decided = deciding_source(conn, issue, CHECKS_FIELD, &id.to_string())?;
        if held.contains(&id) || removed || decided.is_some_and(|decided| decided != source) {
            continue;
        }
        let change = Change::RemoveCheck {
            check: id,
            removed: true,
        };
        plan.push(draft(change), &source, now);
        let at_source = source.strip_prefix(&prefix).unwrap_or(&source);
        plan.removed.push(format!("checks/{at_source}"));
    }
    Ok(())
}

/// Ticks each Check the record has done that pass one added, which had no
/// id to name until then; one tm has ticked or unticked since is left.
fn new_checks_ticked(
    conn: &Connection,
    record: &IssueRecord,
    (project, issue): (ProjectId, Uuid),
    writer: &Writer,
    plan: &mut Plan,
) -> Result<(), StoreError> {
    for check in record.checks.iter().filter(|check| check.done) {
        let source = check_source(record, check);
        let Some(here) = held_check(conn, record, issue, check, &source)? else {
            continue;
        };
        let never_ticked =
            deciding_source(conn, issue, CHECK_DONE_FIELD, &here.id.to_string())?.is_none();
        if here.added_text.is_some() && !here.done && !here.removed && never_ticked {
            let change = Change::TickCheck {
                check: here.id,
                done: true,
            };
            let draft = Draft {
                actor: writer.actor.clone(),
                project,
                subject: issue,
                change,
            };
            plan.push(draft, &source, writer.at);
            plan.written.push(format!("checks/{}/done", check.id));
        }
    }
    Ok(())
}

fn check_source(record: &IssueRecord, check: &CheckRecord) -> String {
    format!("{}#check:{}", record.source, check.id)
}

/// Whether `record` is this Workspace's export of `issue`, however its id is
/// spelled.
fn names_own(record: &IssueRecord, issue: Uuid) -> bool {
    (record.source.strip_prefix(TM_SOURCE)).and_then(|id| Uuid::parse_str(id).ok()) == Some(issue)
}

fn not_own_check(check: &CheckRecord, why: &str) -> StoreError {
    StoreError::Invalid {
        field: CHECKS_FIELD.into(),
        reason: format!(
            "Check {} {why}; this Workspace's export names its Checks by id, so add a new one with tm check",
            check.id
        ),
        valid: Vec::new(),
    }
}

/// A Check already on the Issue for a record's Check.
struct HeldCheck {
    id: Uuid,
    text: String,
    done: bool,
    /// A removal keeps the text and done, which a restore compares.
    removed: bool,
    /// The text it was added with, when this import added it: the base its
    /// text, and its done as unticked, compare against.
    added_text: Option<String>,
}

/// The Check already on the Issue for `check`: the one carrying its source,
/// or for a tm export of this Workspace, the Check its id names.
fn held_check(
    conn: &Connection,
    record: &IssueRecord,
    issue: Uuid,
    check: &CheckRecord,
    source: &str,
) -> Result<Option<HeldCheck>, StoreError> {
    let by_source: Option<(Vec<u8>, String)> = conn
        .query_row(
            "SELECT op_id, payload FROM ops WHERE source = ?1 AND kind = 'add_check' AND issue_id = ?2",
            params![source, issue.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (id, added_text) = match by_source {
        Some((id, payload)) => {
            let Change::AddCheck { text } =
                crate::logged(&format!("Check {source}'s payload"), &payload)?
            else {
                return Err(StoreError::Corrupt(format!("Check {source}'s payload")));
            };
            (uuid_from(&id)?, Some(text))
        }
        // This Workspace's own export names its Checks by id, so one naming
        // no Check here is a mistake, not a new Check.
        None if names_own(record, issue) => match Uuid::parse_str(&check.id) {
            Ok(id) => (id, None),
            Err(_) => return Err(not_own_check(check, "is not a Check id")),
        },
        None => return Ok(None),
    };
    let held: Option<(String, bool, bool)> = conn
        .query_row(
            "SELECT text, done, removed FROM checks WHERE issue_id = ?1 AND op_id = ?2",
            params![issue.as_bytes(), id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if held.is_none() && added_text.is_none() {
        return Err(not_own_check(check, "names no Check on this Issue"));
    }
    Ok(held.map(|(text, done, removed)| HeldCheck {
        id,
        text,
        done,
        removed,
        added_text,
    }))
}

/// A comment new at the source is added at its own time, or `at`; one
/// already held is left, its changed words only reported; one gone from the
/// source is retracted as its own Actor at `now`, unless tm has shown or
/// hidden it since; one back at the source that the import hid is shown.
fn comments_plan(
    conn: &Connection,
    record: &IssueRecord,
    (project, issue): (ProjectId, Uuid),
    at: WallTime,
    now: WallTime,
    plan: &mut Plan,
) -> Result<(), StoreError> {
    let draft = |actor: Actor, change| Draft {
        actor,
        project,
        subject: issue,
        change,
    };
    let mut held = BTreeSet::new();
    for comment in &record.comments {
        let source = comment_source(record, comment);
        if let Some((id, body, retracted)) = held_comment(conn, record, issue, comment, &source)? {
            held.insert(id);
            if body != comment.body {
                plan.changed_comments.push(comment.id.clone());
            }
            let name = format!("comments/{}", comment.id);
            // Back at the source: shown again if the import hid it; one tm hid
            // stays hidden, as a field changed only in tm keeps tm's value.
            if retracted && retraction_source(conn, issue, id)?.as_deref() == Some(&source) {
                let change = Change::Retract {
                    comment: id,
                    retracted: false,
                };
                plan.push(draft(comment_author(conn, id)?, change), &source, now);
                plan.written.push(name);
            }
            continue;
        }
        let written = time("comments", comment.at.as_deref(), at)?;
        let change = Change::Comment {
            body: comment.body.clone(),
        };
        plan.push(draft(comment_actor(comment), change), &source, written);
        plan.written.push(format!("comments/{}", comment.id));
    }

    let prefix = format!("{}#", record.source);
    let gone = {
        let mut stmt = conn.prepare_cached(
            "SELECT op_id, source FROM ops
             WHERE issue_id = ?1 AND kind = 'comment' AND substr(source, 1, length(?2)) = ?2
             ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![issue.as_bytes(), prefix], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (id, source) in gone {
        let id = uuid_from(&id)?;
        // Hidden already, or shown or hidden by tm since, which stands.
        let decided = retraction_source(conn, issue, id)?;
        if held.contains(&id)
            || is_retracted(conn, id)?
            || decided.is_some_and(|decided| decided != source)
        {
            continue;
        }
        let change = Change::Retract {
            comment: id,
            retracted: true,
        };
        plan.push(draft(comment_author(conn, id)?, change), &source, now);
        let at_source = source.strip_prefix(&prefix).unwrap_or(&source);
        plan.removed.push(format!("comments/{at_source}"));
    }
    Ok(())
}

/// [`deciding_source`] for whether a comment is shown.
fn retraction_source(
    conn: &Connection,
    issue: Uuid,
    comment: Uuid,
) -> Result<Option<String>, StoreError> {
    deciding_source(conn, issue, COMMENTS_FIELD, &comment.to_string())
}

/// The source of the write that decides `field`'s element `elem` by the
/// merge rule; empty when it carried none, and none when no such write
/// applied.
fn deciding_source(
    conn: &Connection,
    issue: Uuid,
    field: &str,
    elem: &str,
) -> Result<Option<String>, StoreError> {
    let source: Option<Option<String>> = conn
        .query_row(
            "SELECT o.source FROM field_versions v JOIN ops o ON o.op_id = v.op_id
             WHERE v.issue_id = ?1 AND v.field = ?2 AND v.elem = ?3",
            params![issue.as_bytes(), field, elem],
            |row| row.get(0),
        )
        .optional()?;
    Ok(source.map(Option::unwrap_or_default))
}

fn is_retracted(conn: &Connection, comment: Uuid) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT retracted FROM comments WHERE op_id = ?1",
        [comment.as_bytes()],
        |row| row.get(0),
    )?)
}

/// The Actor who wrote comment `comment`, who alone may retract it.
fn comment_author(conn: &Connection, comment: Uuid) -> Result<Actor, StoreError> {
    let (name, human): (String, Option<String>) = conn.query_row(
        "SELECT actor, on_behalf_of FROM ops WHERE op_id = ?1",
        [comment.as_bytes()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(human.map_or_else(|| Actor::human(&name), |human| Actor::agent(&name, &human)))
}

/// The comment already on the Issue for `comment`, with its words and whether
/// it is retracted: the one carrying its source, or for a tm export of this
/// Workspace, the comment its id names.
fn held_comment(
    conn: &Connection,
    record: &IssueRecord,
    issue: Uuid,
    comment: &CommentRecord,
    source: &str,
) -> Result<Option<(Uuid, String, bool)>, StoreError> {
    let by_source: Option<Vec<u8>> = conn
        .query_row(
            "SELECT op_id FROM ops WHERE source = ?1 AND kind = 'comment' AND issue_id = ?2",
            params![source, issue.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let id = match by_source {
        Some(id) => uuid_from(&id)?,
        None if names_own(record, issue) => match Uuid::parse_str(&comment.id) {
            Ok(id) => id,
            Err(_) => return Ok(None),
        },
        None => return Ok(None),
    };
    let held: Option<(String, bool)> = conn
        .query_row(
            "SELECT body, retracted FROM comments WHERE issue_id = ?1 AND op_id = ?2",
            params![issue.as_bytes(), id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(held.map(|(body, retracted)| (id, body, retracted)))
}

/// The record's Links, keyed as each is filed: under its canonical source,
/// which may be the other Issue.
fn wanted_links(
    conn: &Connection,
    scheme: &Scheme,
    record: &IssueRecord,
    issue: Uuid,
) -> Result<BTreeSet<(Uuid, String)>, StoreError> {
    let mut wanted = BTreeSet::new();
    for record_link in &record.links {
        let def = link_def(scheme, &record_link.link_type)?;
        let target = resolve(conn, link::FIELD, &record_link.target)?;
        let (from, to) = def.canonical(issue, target);
        wanted.insert((from, link::elem(def.id, to)));
    }
    Ok(wanted)
}

/// Which relations pass two compares, and how much of them it writes.
struct Relations<'a> {
    issue: Uuid,
    /// Every Link the file lists; one a record dropped that another lists is
    /// left to that one.
    listed: &'a BTreeSet<(Uuid, String)>,
    /// Only what the Issue loses, written before anything it gains.
    detach: bool,
}

/// The Links filed under `issue`: its outward ones, and symmetric ones whose
/// canonical source is the other Issue.
fn held_links(conn: &Connection, issue: Uuid) -> Result<BTreeSet<(Uuid, String)>, StoreError> {
    let mut stmt =
        conn.prepare_cached("SELECT type, src, dst FROM links WHERE src = ?1 OR dst = ?1")?;
    let rows = stmt.query_map([issue.as_bytes()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, Vec<u8>>(2)?,
        ))
    })?;
    let mut held = BTreeSet::new();
    for row in rows {
        let (link_type, src, dst) = row?;
        let (src, dst) = (uuid_from(&src)?, uuid_from(&dst)?);
        let symmetric = link::link_type(&link_type).is_some_and(|def| def.symmetric);
        if src == issue || symmetric {
            held.insert((src, link::elem(&link_type, dst)));
        }
    }
    Ok(held)
}

/// The Issue reference fields pass two compares, each with the reference the
/// record gives it. Only a parent can close a cycle, so the others wait for
/// the pass that attaches.
fn references<'r>(
    scheme: &Scheme,
    record: &'r IssueRecord,
    detach: bool,
) -> Vec<(String, Option<&'r str>)> {
    let mut references = vec![("parent".to_owned(), record.parent.as_deref())];
    if !detach {
        references.extend(
            record
                .fields
                .iter()
                .filter(|(field, _)| in_pass_two(scheme, record, field))
                .map(|(field, value)| (field.clone(), value.as_str())),
        );
    }
    references
}

/// The Issue's parent, other Issue references and outward Links compared
/// three ways.
fn relations_plan(
    conn: &Connection,
    scheme: &Scheme,
    record: &IssueRecord,
    target: &Relations<'_>,
    writer: &Writer,
) -> Result<Plan, StoreError> {
    let Relations {
        issue,
        listed,
        detach,
    } = *target;
    let source = record.source.as_str();
    let current = view(conn, scheme, issue)?;
    let adopted = adopted(conn, source, issue)?;
    let mut plan = Plan::default();
    let draft = |project, subject, change| Draft {
        actor: writer.actor.clone(),
        project,
        subject,
        change,
    };

    for (field, reference) in references(scheme, record, detach) {
        let wanted = match reference {
            Some(reference) => json!(resolve(conn, &field, reference)?.to_string()),
            None => Value::Null,
        };
        let base_ref = base_value(&base(conn, source, Some(issue), &field)?, issue, adopted);
        let tm = current.fields.get(&field).cloned().unwrap_or(Value::Null);
        match decide(&wanted, base_ref.as_ref(), &tm) {
            // A parent moving to another Issue lets go of the old one first.
            Decision::Write if detach && !wanted.is_null() => {
                if !tm.is_null() {
                    let change = set(&field, Value::Null);
                    plan.push(draft(current.project, issue, change), source, writer.at);
                }
            }
            Decision::Conflict if detach => {}
            Decision::Keep => {}
            Decision::Write => {
                let change = set(&field, wanted);
                plan.push(draft(current.project, issue, change), source, writer.at);
                plan.written.push(field);
            }
            Decision::Conflict => plan.conflicts.push(Conflict {
                field,
                tm,
                source: wanted,
                reason: None,
            }),
        }
    }

    let wanted = wanted_links(conn, scheme, record, issue)?;
    let base = base(conn, source, None, link::FIELD)?;
    let held = held_links(conn, issue)?;
    let keys: BTreeSet<&(Uuid, String)> = wanted.iter().chain(base.keys()).chain(&held).collect();
    for key @ (subject, elem) in keys {
        let Some((link_type, target)) = elem
            .split_once('/')
            .and_then(|(link_type, target)| Some((link_type, Uuid::parse_str(target).ok()?)))
        else {
            return Err(StoreError::Corrupt(format!("Link element {elem:?}")));
        };
        let want = wanted.contains(key);
        if !want && listed.contains(key) {
            continue;
        }
        let had = base_member(&base, key, adopted);
        let has = crate::validate::has_link(conn, link_type, *subject, target)?;
        let name = format!("{}/{elem}", link::FIELD);
        match decide(&want, had.as_ref(), &has) {
            Decision::Write if detach && want => {}
            Decision::Conflict if detach => {}
            Decision::Keep => {}
            Decision::Write => {
                let project =
                    issue_project(conn, *subject)?.ok_or(StoreError::UnknownIssue(*subject))?;
                let change = Change::Link {
                    link_type: link_type.to_owned(),
                    target,
                    present: want,
                };
                plan.push(draft(project, *subject, change), source, writer.at);
                plan.note(name, want);
            }
            Decision::Conflict => plan.conflicts.push(Conflict {
                field: name,
                tm: json!(has),
                source: json!(want),
                reason: None,
            }),
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_blames_the_file_only_for_what_the_file_holds() {
        let fix = "; fix the line and import the file again";
        let batch = Uuid::from_u128(1);
        let stays = format!("batches {batch} were written before it and stay");
        let of_the_file = StoreError::Invalid {
            field: "status".into(),
            reason: "is not one".into(),
            valid: Vec::new(),
        };
        assert_eq!(kept(&of_the_file, &[]), format!("nothing was written{fix}"));
        assert_eq!(kept(&of_the_file, &[batch]), format!("{stays}{fix}"));
        for of_the_store in [
            StoreError::Corrupt("x".into()),
            StoreError::Op(OpError::Unknown("add_widget".into())),
            StoreError::Sqlite(rusqlite::Error::InvalidQuery),
            StoreError::Busy(rusqlite::Error::InvalidQuery),
        ] {
            assert_eq!(kept(&of_the_store, &[]), "nothing was written");
            assert_eq!(kept(&of_the_store, &[batch]), stays);
        }
    }
}
