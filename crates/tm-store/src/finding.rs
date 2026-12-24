//! Findings (ADR 0024): applying their operations, the checks a write of one
//! meets, and reading them.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use tm_core::finding::{Finding, Refusal, Set, State};
use tm_core::{Actor, Change, Op, ProjectId, link};
use uuid::Uuid;

use crate::apply::{Version, Versions, issue_project, project_from, record_in, uuid_from, wins_in};
use crate::{Draft, NewIssue, Store, StoreError, drafts, project};

/// A Finding as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingView {
    pub id: Uuid,
    pub project: ProjectId,
    pub finding: Finding,
    pub state: State,
    pub removed: bool,
    /// Who added it, the human an Agent added it for, and when.
    pub added_by: String,
    pub added_for: Option<String>,
    pub added_ms: i64,
    /// Who settled it, the human an Agent settled it for, and when; none
    /// while it is open.
    pub settled_by: Option<String>,
    pub settled_for: Option<String>,
    pub settled_ms: Option<i64>,
}

/// What [`Store::add_finding`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub finding: Uuid,
    /// The state the same Finding already held, when one did.
    pub held: Option<State>,
    /// Empty when the held one stays as it is.
    pub ops: Vec<Op>,
}

impl Store {
    /// Adds `finding` to `project` in `state`. When the Project already holds
    /// the same one, its state changes instead where [`State::yields_to`]
    /// says so, and nothing is written otherwise.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] for a field a Finding may not hold, or as
    /// [`Store::append_all`].
    pub fn add_finding(
        &mut self,
        actor: &Actor,
        project: ProjectId,
        finding: Finding,
        state: State,
    ) -> Result<Added, StoreError> {
        // Here and below before the held ones are searched, so a mistake never
        // reads as held.
        finding.check().map_err(invalid)?;
        let writer = actor.clone();
        let mut found = None;
        let ops = self.append_with(Vec::new(), |tx, _| {
            reviewed(tx, project, &finding)?;
            let same = finding.sameness();
            let held =
                (live(tx, project)?.into_iter()).find(|held| held.finding.sameness() == same);
            let (id, changes) = match &held {
                Some(held) if held.state.yields_to(&state) => (held.id, vec![set(state)]),
                Some(held) => (held.id, Vec::new()),
                None => {
                    let add = Change::AddFinding {
                        finding: Box::new(finding),
                    };
                    let settled = (state != State::Open).then(|| set(state));
                    (
                        Uuid::now_v7(),
                        std::iter::once(add).chain(settled).collect(),
                    )
                }
            };
            found = Some((id, held.map(|held| held.state)));
            Ok(drafts(&writer, project, id, changes))
        })?;
        let (finding, held) =
            found.ok_or_else(|| StoreError::Corrupt("adding a Finding planned nothing".into()))?;
        Ok(Added {
            finding,
            held,
            ops: ops.unpassed(),
        })
    }

    /// Sets Finding `id`'s state; writes nothing when it already holds it, as
    /// a fixed one does when no commit is given.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownFinding`], [`StoreError::Invalid`] for a blank
    /// reason, or as [`Store::append_all`].
    pub fn settle_finding(
        &mut self,
        actor: &Actor,
        id: Uuid,
        state: State,
    ) -> Result<Vec<Op>, StoreError> {
        let writer = actor.clone();
        self.append_with(Vec::new(), |tx, _| {
            let held = held(tx, id)?;
            let fixed_again =
                state == State::Fixed { commit: None } && matches!(held.state, State::Fixed { .. });
            if held.state == state || fixed_again {
                return Ok(Vec::new());
            }
            Ok(drafts(&writer, held.project, id, vec![set(state)]))
        })
        .map(crate::Written::unpassed)
    }

    /// Creates `new` and defers Finding `id` to it in one batch, linked as
    /// derived from the Issue under review when there is one.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] when an Issue already carries it, or as [`Store::settle_finding`] and [`Store::create`].
    pub fn defer_finding(
        &mut self,
        actor: &Actor,
        id: Uuid,
        new: &NewIssue,
    ) -> Result<(Uuid, Vec<Op>), StoreError> {
        let writer = actor.clone();
        let issue = Uuid::now_v7();
        let project = self.read(|store| held(&store.conn, id))?.project;
        let mut changes = new.changes(self.schemes.of_in(&self.conn, project)?);
        let ops = self.append_with(Vec::new(), |tx, _| {
            let held = held(tx, id)?;
            // A command run twice would otherwise leave a second Issue behind.
            if let State::Deferred { issue } = held.state {
                let carrier = crate::shown_key(project::key_of(tx, issue)?.as_deref(), issue);
                return Err(invalid((
                    "state",
                    format!(
                        "is already deferred to {carrier}; reopen the Finding to defer it anew"
                    ),
                )));
            }
            if let Some(reviewed) = held.finding.issue {
                changes.push(Change::Link {
                    link_type: link::DERIVED_FROM.into(),
                    target: reviewed,
                    present: true,
                });
            }
            let mut all: Vec<Draft> = drafts(&writer, project, issue, changes);
            all.extend(drafts(
                &writer,
                project,
                id,
                vec![set(State::Deferred { issue })],
            ));
            Ok(all)
        })?;
        Ok((issue, ops.unpassed()))
    }

    /// The Findings in `project`, the newest first.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn findings(&self, project: ProjectId) -> Result<Vec<FindingView>, StoreError> {
        self.read(|store| live(&store.conn, project))
    }

    /// The Findings on `issue`, the newest first.
    ///
    /// # Errors
    ///
    /// As [`Store::findings`].
    pub fn issue_findings(&self, issue: Uuid) -> Result<Vec<FindingView>, StoreError> {
        self.read(|store| matching(&store.conn, "issue_id = ?1", [issue.as_bytes()]))
    }

    /// The Findings deferred to `issue`, which carries them, the newest first.
    ///
    /// # Errors
    ///
    /// As [`Store::findings`].
    pub fn carried_findings(&self, issue: Uuid) -> Result<Vec<FindingView>, StoreError> {
        let state = json(&State::Deferred { issue })?;
        self.read(|store| matching(&store.conn, "state = ?1", [state]))
    }

    /// The Findings in any of `projects`, or only the open ones, the newest
    /// first whichever Project each is in.
    ///
    /// # Errors
    ///
    /// As [`Store::findings`].
    pub fn findings_in(
        &self,
        projects: &[ProjectId],
        only_open: bool,
    ) -> Result<Vec<FindingView>, StoreError> {
        let ids: Vec<String> = projects.iter().map(ProjectId::to_string).collect();
        let (ids, open) = (json(&ids)?, json(&State::Open)?);
        let which = "project IN (SELECT value FROM json_each(?1)) AND (state = ?2 OR NOT ?3)";
        self.read(|store| matching(&store.conn, which, params![ids, open, only_open]))
    }
}

pub(crate) fn set(state: State) -> Change {
    Change::SetFinding {
        set: Set::State(state),
    }
}

fn invalid((field, reason): Refusal) -> StoreError {
    StoreError::Invalid {
        field: field.into(),
        reason,
        valid: Vec::new(),
    }
}

const COLUMNS: &str = "id, project, content, state, removed, added_by, added_for, added_ms,
     settled_by, settled_for, settled_ms";

/// A `findings` row as selected in [`COLUMNS`] order, before it is parsed.
struct Row {
    id: Vec<u8>,
    project: String,
    content: String,
    state: String,
    removed: bool,
    added: (String, Option<String>, i64),
    settled: (Option<String>, Option<String>, Option<i64>),
}

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: row.get(0)?,
        project: row.get(1)?,
        content: row.get(2)?,
        state: row.get(3)?,
        removed: row.get(4)?,
        added: (row.get(5)?, row.get(6)?, row.get(7)?),
        settled: (row.get(8)?, row.get(9)?, row.get(10)?),
    })
}

fn finish(row: Row) -> Result<FindingView, StoreError> {
    let corrupt = |err| StoreError::Corrupt(format!("a Finding: {err}"));
    let (added_by, added_for, added_ms) = row.added;
    let state = serde_json::from_str(&row.state).map_err(corrupt)?;
    let (settled_by, settled_for, settled_ms) = match state {
        State::Open => (None, None, None),
        _ => row.settled,
    };
    Ok(FindingView {
        id: uuid_from(&row.id)?,
        project: project_from(&row.project)?,
        finding: serde_json::from_str(&row.content).map_err(corrupt)?,
        state,
        removed: row.removed,
        added_by,
        added_for,
        added_ms,
        settled_by,
        settled_for,
        settled_ms,
    })
}

pub(crate) fn read(conn: &Connection, id: Uuid) -> Result<Option<FindingView>, StoreError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM findings WHERE id = ?1"),
        [id.as_bytes()],
        row,
    )
    .optional()?
    .map(finish)
    .transpose()
}

/// Finding `id`, unless an undo removed it.
fn held(conn: &Connection, id: Uuid) -> Result<FindingView, StoreError> {
    read(conn, id)?
        .filter(|finding| !finding.removed)
        .ok_or(StoreError::UnknownFinding(id))
}

pub(crate) fn live(conn: &Connection, project: ProjectId) -> Result<Vec<FindingView>, StoreError> {
    matching(conn, "project = ?1", [project.to_string()])
}

/// The Findings `which`, an SQL condition over `given`, picks, less those an
/// undo removed, the newest first.
fn matching(
    conn: &Connection,
    which: &str,
    given: impl rusqlite::Params,
) -> Result<Vec<FindingView>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM findings WHERE {which} AND removed = 0
         ORDER BY created_hlc DESC, id DESC"
    ))?;
    let rows = stmt.query_map(given, row)?;
    rows.map(|finding| finish(finding?)).collect()
}

fn json(value: &impl Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|err| StoreError::Corrupt(format!("a Finding: {err}")))
}

/// Applies a Finding operation.
pub(crate) fn apply(
    tx: &Transaction<'_>,
    op: &Op,
    change: &Change,
    version: &Version,
) -> Result<(), StoreError> {
    let set = match change {
        Change::AddFinding { finding } => {
            Versions::Finding.insert(tx, op, StoreError::DuplicateFinding(op.subject))?;
            tx.execute(
                "UPDATE findings SET content = ?2, issue_id = ?3, added_by = ?4, added_for = ?5,
                 added_ms = ?6, state = ?7 WHERE id = ?1",
                params![
                    op.subject.as_bytes(),
                    json(finding)?,
                    finding.issue.as_ref().map(Uuid::as_bytes),
                    op.actor,
                    op.on_behalf_of,
                    op.utc_ms,
                    json(&State::Open)?
                ],
            )?;
            return Ok(());
        }
        Change::SetFinding { set } => Some(set),
        Change::FindingSource => None,
        _ => unreachable!("only Finding kinds reach here"),
    };
    Versions::Finding.owned(tx, op, StoreError::UnknownFinding(op.subject), |expected| {
        StoreError::FindingMismatch {
            finding: op.subject,
            expected,
            found: op.project,
        }
    })?;
    // Its source is on the operation, which every reader looks up there.
    let Some(set) = set else { return Ok(()) };
    let field = set.field();
    if !wins_in(tx, Versions::Finding, op.subject, field, "", version)? {
        return Ok(());
    }
    record_in(
        tx,
        Versions::Finding,
        op.subject,
        (field, ""),
        true,
        version,
    )?;
    match set {
        Set::State(state) => tx.execute(
            "UPDATE findings SET state = ?2, settled_by = ?3, settled_for = ?4, settled_ms = ?5
             WHERE id = ?1",
            params![
                op.subject.as_bytes(),
                json(state)?,
                op.actor,
                op.on_behalf_of,
                op.utc_ms
            ],
        )?,
        Set::Removed(removed) => tx.execute(
            "UPDATE findings SET removed = ?2 WHERE id = ?1",
            params![op.subject.as_bytes(), removed],
        )?,
    };
    Ok(())
}

/// Applies a mark that a review was imported, or its import undone.
pub(crate) fn mark(
    tx: &Transaction<'_>,
    op: &Op,
    change: &Change,
    version: &Version,
) -> Result<(), StoreError> {
    let Change::MarkReview { imported, .. } = change else {
        unreachable!("only a review's mark reaches here")
    };
    crate::notifications::mark(tx, op, ("review_marks", "imported", *imported), version)
}

/// Whether the review marked by record `id` stands imported.
pub(crate) fn imported(conn: &Connection, id: Uuid) -> Result<bool, StoreError> {
    let imported: Option<bool> = conn
        .query_row(
            "SELECT imported FROM review_marks WHERE id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(imported.unwrap_or(false))
}

/// Refuses an Issue under review that does not exist, or is in another
/// Project, which could show the Finding but not settle it.
pub(crate) fn reviewed(
    tx: &Transaction<'_>,
    project: ProjectId,
    finding: &Finding,
) -> Result<(), StoreError> {
    let Some(issue) = finding.issue else {
        return Ok(());
    };
    match issue_project(tx, issue)? {
        None => Err(StoreError::UnknownIssue(issue)),
        Some(held) if held == project => Ok(()),
        Some(_) => Err(invalid((
            "issue",
            "is in another Project; record the Finding where that one is mapped".into(),
        ))),
    }
}

/// The checks a write of a Finding operation meets, which replay does not
/// repeat: its fields hold to [`Finding::check`] and [`State::check`], the
/// Issues it names exist, the one under review in its own Project, and one an undo removed takes no write but the one
/// bringing it back.
pub(crate) fn check(
    tx: &Transaction<'_>,
    (project, id): (ProjectId, Uuid),
    change: Change,
) -> Result<Change, StoreError> {
    match &change {
        Change::AddFinding { finding } => {
            finding.check().map_err(invalid)?;
            reviewed(tx, project, finding)?;
            if Versions::Finding.project_of(tx, id)?.is_some() {
                return Err(StoreError::DuplicateFinding(id));
            }
        }
        Change::FindingSource => {
            held(tx, id)?;
        }
        Change::SetFinding {
            set: Set::Removed(_),
        } => {
            read(tx, id)?.ok_or(StoreError::UnknownFinding(id))?;
        }
        Change::SetFinding {
            set: Set::State(state),
        } => {
            state.check().map_err(invalid)?;
            if let State::Deferred { issue } = state
                && issue_project(tx, *issue)?.is_none()
            {
                return Err(StoreError::UnknownIssue(*issue));
            }
            held(tx, id)?;
        }
        _ => unreachable!("only Finding kinds reach here"),
    }
    Ok(change)
}
