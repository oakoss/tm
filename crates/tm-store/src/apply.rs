//! Applies one operation to the projection tables. The same code runs for a
//! new write and for a rebuild, so the two cannot disagree.
//!
//! Operations are applied in canonical order: acknowledged ones by
//! `server_seq`, then pending ones by `hlc`. Sync must re-apply pending
//! operations after the ones it pulls, because `Version::beats` is decided
//! pairwise and is not guaranteed to commute.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value as Json;
use tm_core::gate::Gate;
use tm_core::notification::Site;
use tm_core::op::{
    CHECK_DONE_FIELD, CHECK_TEXT_FIELD, CHECKS_FIELD, COMMENT_BODY_FIELD, COMMENTS_FIELD, OpError,
};
use tm_core::scheme::{WAITING_ON, priority_rank};
use tm_core::snooze::{self, Snooze};
use tm_core::{Change, Hlc, Op, ProjectId, Subject, link};
use uuid::Uuid;

use crate::read::CommentRole;
use crate::{StoreError, project, shortlist};

/// What decides a field: the winning operation's position and clock.
pub(crate) struct Version {
    hlc: Hlc,
    replica_id: Uuid,
    op_id: Uuid,
    base_seq: u64,
    server_seq: Option<u64>,
    server_received_ms: Option<u64>,
}

impl Version {
    /// A logged operation's version from its `ops` row: `hlc`, `replica_id`,
    /// `op_id`, `base_seq`, `server_seq` and `server_received_ms`, in that
    /// order from `first`.
    pub(crate) fn from_row(row: &rusqlite::Row<'_>, first: usize) -> Result<Self, StoreError> {
        Ok(Self {
            hlc: Hlc::from_raw(rust_int(row.get(first)?)?),
            replica_id: uuid_from(&row.get::<_, Vec<u8>>(first + 1)?)?,
            op_id: uuid_from(&row.get::<_, Vec<u8>>(first + 2)?)?,
            base_seq: rust_int(row.get(first + 3)?)?,
            server_seq: row
                .get::<_, Option<i64>>(first + 4)?
                .map(rust_int)
                .transpose()?,
            server_received_ms: row
                .get::<_, Option<i64>>(first + 5)?
                .map(rust_int)
                .transpose()?,
        })
    }

    pub(crate) const fn op_id(&self) -> Uuid {
        self.op_id
    }

    fn of(op: &Op, server_seq: Option<u64>, server_received_ms: Option<u64>) -> Self {
        Self {
            hlc: op.hlc,
            replica_id: op.replica_id,
            op_id: op.op_id,
            base_seq: op.base_seq,
            server_seq,
            server_received_ms,
        }
    }

    /// ADR 0006: a pending edit shows over acknowledged ones on its own
    /// Replica; between acknowledged operations, one that saw the other wins,
    /// and concurrent ones go to the later capped clock.
    pub(crate) fn beats(&self, current: &Self) -> bool {
        match (self.server_seq, current.server_seq) {
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (Some(seq), Some(current_seq)) => {
                if self.base_seq >= current_seq {
                    true
                } else if current.base_seq >= seq {
                    false
                } else {
                    self.rank() > current.rank()
                }
            }
            (None, None) => self.rank() > current.rank(),
        }
    }

    /// The clock order alone, for a record whose writes span Projects and so
    /// share no server position.
    pub(crate) fn rank(&self) -> (Hlc, Uuid, Uuid) {
        let hlc = self
            .server_received_ms
            .map_or(self.hlc, |ms| self.hlc.capped(ms));
        (hlc, self.replica_id, self.op_id)
    }
}

/// Where the operation sits: its server position, if acknowledged, and the
/// Key its `create` was assigned, if any.
#[derive(Clone, Copy, Default)]
pub(crate) struct Effects<'a> {
    pub(crate) server_seq: Option<u64>,
    pub(crate) server_received_ms: Option<u64>,
    pub(crate) assigned_key: Option<&'a str>,
}

/// Applies `op`. `Ok(Some(reason))` means it was kept but did not take full
/// effect, such as a create whose Key could not be recorded; replay records
/// the reason as written rather than dropping the operation.
pub(crate) fn apply(
    tx: &Transaction<'_>,
    op: &Op,
    effects: Effects<'_>,
) -> Result<Option<String>, StoreError> {
    let Effects {
        server_seq,
        server_received_ms,
        assigned_key,
    } = effects;
    let change = op.change()?;
    let version = Version::of(op, server_seq, server_received_ms);
    match change.subject() {
        Subject::Project => return project::apply(tx, op, change).map(|()| None),
        Subject::Issue => check_filed(tx, op, &change)?,
        other => return apply_record(tx, op, &change, other, &version).map(|()| None),
    }
    let site = change.site();
    match change {
        Change::Create => return create(tx, op, assigned_key),
        Change::CreateProject { .. }
        | Change::RenameProject { .. }
        | Change::CreateShortlist
        | Change::SetShortlist { .. }
        | Change::ShortlistActor { .. }
        | Change::ShortlistSource
        | Change::CreateMemory
        | Change::SetMemory { .. }
        | Change::MemorySource
        | Change::AddFinding { .. }
        | Change::SetFinding { .. }
        | Change::FindingSource
        | Change::MarkReview { .. }
        | Change::SetName { .. }
        | Change::SetRead { .. } => {
            unreachable!(
                "Project, Short-list, memory, Finding, name and read operations return above"
            )
        }
        Change::SetField { field, value, .. } => {
            set_value(tx, op, (&field, &value), site, &version)?;
        }
        Change::Add {
            field,
            elem,
            elem_label,
            ..
        } => {
            let (elem, display) = label_key(&field, &elem, elem_label);
            set_member(
                tx,
                op.subject,
                &field,
                &elem,
                true,
                display.as_deref(),
                &version,
            )?;
        }
        Change::Remove { field, elem, .. } => {
            let (elem, _) = label_key(&field, &elem, None);
            set_member(tx, op.subject, &field, &elem, false, None, &version)?;
        }
        Change::Link {
            link_type,
            target,
            present,
        } => link(tx, op.subject, &link_type, target, present, &version)?,
        // A lost take or release changes nothing, so it is not activity
        // either; nor is a renewal, which a write to another Issue carries.
        Change::Claim { action } => {
            if let Some(lost) = crate::claim::apply(tx, op, &action)? {
                return Ok(Some(lost));
            }
            if crate::snooze::is_renewal(&action) {
                return Ok(None);
            }
        }
        Change::Retract { comment, retracted } => {
            retract(tx, op.subject, comment, retracted, &version)?;
        }
        change @ (Change::EditComment { .. }
        | Change::AddCheck { .. }
        | Change::TickCheck { .. }
        | Change::EditCheck { .. }
        | Change::RemoveCheck { .. }
        | Change::AddGate { .. }
        | Change::LiftGate { .. }) => {
            if let Some(reason) = refusable(tx, op, change, site, &version)? {
                return Ok(Some(reason));
            }
        }
        passed @ Change::PassedClaim { .. } => crate::notifications::passed(tx, op, &passed)?,
        Change::Comment { body } => comment(tx, op, (&body, site), None, &[])?,
        Change::Ask { body, options } => {
            comment(tx, op, (&body, site), Some(CommentRole::Question), &options)?;
        }
        Change::Answer { body } => comment(tx, op, (&body, site), Some(CommentRole::Answer), &[])?,
        Change::Withdraw { body } => {
            comment(tx, op, (&body, site), Some(CommentRole::Withdrawn), &[])?;
        }
    }
    active(tx, op, &version)?;
    Ok(None)
}

/// Records `op` on its Issue as activity, which every operation is, comments
/// included.
fn active(tx: &Transaction<'_>, op: &Op, version: &Version) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE issues SET updated_ms = max(updated_ms, ?1), active_hlc = max(active_hlc, ?2)
         WHERE id = ?3",
        params![
            op.utc_ms,
            sql_int(version.rank().0.raw())?,
            op.subject.as_bytes()
        ],
    )?;
    Ok(())
}

/// Applies a change to a record other than an Issue or Project, which never
/// touches an Issue's version or activity.
fn apply_record(
    tx: &Transaction<'_>,
    op: &Op,
    change: &Change,
    subject: Subject,
    version: &Version,
) -> Result<(), StoreError> {
    match subject {
        Subject::Shortlist => shortlist::apply(tx, op, change, version),
        Subject::Memory => crate::memory::apply(tx, op, change, version),
        Subject::Finding => crate::finding::apply(tx, op, change, version),
        Subject::Review => crate::finding::mark(tx, op, change, version),
        Subject::Person => crate::people::apply(tx, op, change, version),
        Subject::Notification => crate::notifications::apply(tx, op, change, version),
        Subject::Issue | Subject::Project => unreachable!("Issues and Projects apply above"),
    }
}

fn comment(
    tx: &Transaction<'_>,
    op: &Op,
    (body, site): (&str, Option<Site>),
    role: Option<CommentRole>,
    options: &[String],
) -> Result<(), StoreError> {
    let options = (!options.is_empty())
        .then(|| serde_json::to_string(options))
        .transpose()
        .map_err(OpError::from)?;
    tx.execute(
        "INSERT INTO comments
         (op_id, issue_id, actor, body, hlc, utc_ms, offset_min, retracted, role, options)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, coalesce(
           (SELECT present FROM field_versions
            WHERE issue_id = ?2 AND field = ?8 AND elem = ?9), 0), ?10, ?11)",
        params![
            op.op_id.as_bytes(),
            op.subject.as_bytes(),
            op.actor,
            body,
            sql_int(op.hlc.raw())?,
            op.utc_ms,
            op.offset_min,
            COMMENTS_FIELD,
            op.op_id.to_string(),
            role.map(CommentRole::as_str),
            options,
        ],
    )?;
    crate::notifications::comment(tx, op, site, body)?;
    if role.is_none() {
        pending_edit(tx, op)?;
    }
    Ok(())
}

/// Gives a comment the text of an edit that replayed before it, as the
/// insert takes a retraction that did.
fn pending_edit(tx: &Transaction<'_>, op: &Op) -> Result<(), StoreError> {
    let edit: Option<(String, i64)> = tx
        .query_row(
            "SELECT o.payload, o.utc_ms FROM field_versions v JOIN ops o ON o.op_id = v.op_id
             WHERE v.issue_id = ?1 AND v.field = ?2 AND v.elem = ?3",
            params![
                op.subject.as_bytes(),
                COMMENT_BODY_FIELD,
                op.op_id.to_string()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((payload, edited_ms)) = edit else {
        return Ok(());
    };
    let Change::EditComment { body, .. } =
        crate::logged(&format!("the edit of comment {}", op.op_id), &payload)?
    else {
        return Err(StoreError::Corrupt(format!(
            "the edit of comment {} is no edit",
            op.op_id
        )));
    };
    tx.execute(
        "UPDATE comments SET body = ?1, edited_ms = ?2 WHERE op_id = ?3",
        params![body, edited_ms, op.op_id.as_bytes()],
    )?;
    Ok(())
}

/// `base_seq` and `server_seq` are per Project, so an Issue operation filed
/// under another Project would compare positions from different chains.
fn check_filed(tx: &Transaction<'_>, op: &Op, change: &Change) -> Result<(), StoreError> {
    if matches!(change, Change::Create) {
        if !project::exists(tx, op.project)? {
            return Err(StoreError::UnknownProject(op.project));
        }
        return Ok(());
    }
    let expected = issue_project(tx, op.subject)?.ok_or(StoreError::UnknownIssue(op.subject))?;
    if expected != op.project {
        return Err(StoreError::ProjectMismatch {
            issue: op.subject.into(),
            expected,
            found: op.project,
        });
    }
    Ok(())
}

/// Hides or shows comment `comment` if this retraction wins. The state is
/// recorded even before the comment replays, which takes it on arrival.
fn retract(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    comment: Uuid,
    retracted: bool,
    version: &Version,
) -> Result<(), StoreError> {
    let elem = comment.to_string();
    if !wins(tx, issue_id, COMMENTS_FIELD, &elem, version)? {
        return Ok(());
    }
    record(tx, issue_id, COMMENTS_FIELD, &elem, retracted, version)?;
    tx.execute(
        "UPDATE comments SET retracted = ?1 WHERE op_id = ?2 AND issue_id = ?3",
        params![retracted, comment.as_bytes(), issue_id.as_bytes()],
    )?;
    Ok(())
}

fn set_value(
    tx: &Transaction<'_>,
    op: &Op,
    (field, value): (&str, &Json),
    site: Option<Site>,
    version: &Version,
) -> Result<(), StoreError> {
    // Checked before anything is written, so a value that does not fit
    // leaves the projection untouched.
    let target = target(field, value)?;
    if let Some(text) = value.as_str() {
        crate::notifications::description(tx, op, site, text)?;
    }
    if wins(tx, op.subject, field, "", version)? {
        record(tx, op.subject, field, "", true, version)?;
        if field == WAITING_ON {
            return derive_waiting_on(tx, op.subject);
        }
        write_target(tx, op.subject, field, target)?;
        if field == snooze::FIELD {
            let until_ms = match value.as_str().and_then(Snooze::parse) {
                Some(Snooze::Until(until_ms)) => Some(until_ms),
                Some(Snooze::Activity) | None => None,
            };
            tx.execute(
                "UPDATE issues SET snooze_ms = ?1, snooze_hlc = ?2 WHERE id = ?3",
                params![
                    until_ms,
                    sql_int(version.rank().0.raw())?,
                    op.subject.as_bytes()
                ],
            )?;
        }
    }
    Ok(())
}

/// Applies a comment edit, Check or Gate operation; why it does not apply,
/// when it names a comment, Check or Gate of another Issue.
fn refusable(
    tx: &Transaction<'_>,
    op: &Op,
    change: Change,
    site: Option<Site>,
    version: &Version,
) -> Result<Option<String>, StoreError> {
    match change {
        Change::EditComment { comment, body } => {
            edit_comment(tx, op, (comment, &body), site, version)
        }
        Change::AddGate { gate } => add_gate(tx, op, &gate).map(|()| None),
        Change::LiftGate { gate, lifted } => lift_gate(tx, op, (gate, lifted), version),
        change => apply_check(tx, op, change, version),
    }
}

fn apply_check(
    tx: &Transaction<'_>,
    op: &Op,
    change: Change,
    version: &Version,
) -> Result<Option<String>, StoreError> {
    let check = match &change {
        Change::AddCheck { text } => return add_check(tx, op, text).map(|()| None),
        Change::TickCheck { check, .. }
        | Change::EditCheck { check, .. }
        | Change::RemoveCheck { check, .. } => *check,
        other => unreachable!("{} is no Check operation", other.kind()),
    };
    // Read from the log, which holds the Check even before replay reaches
    // it; one not logged yet takes the state on arrival.
    let on: Option<Vec<u8>> = tx
        .query_row(
            "SELECT issue_id FROM ops WHERE op_id = ?1",
            [check.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    if on.is_some_and(|on| on != op.subject.as_bytes()) {
        return Ok(Some(format!("Check {check} is on another Issue")));
    }
    let flag = |on: bool| (on, SqlValue::Integer(on.into()));
    let (field, column, (present, value)) = match change {
        Change::TickCheck { done, .. } => (CHECK_DONE_FIELD, "done", flag(done)),
        Change::RemoveCheck { removed, .. } => (CHECKS_FIELD, "removed", flag(removed)),
        Change::EditCheck { text, .. } => (CHECK_TEXT_FIELD, "text", (true, SqlValue::Text(text))),
        other => unreachable!("{} is no Check operation", other.kind()),
    };
    check_state(
        tx,
        op.subject,
        (field, column),
        check,
        (present, value),
        version,
    )?;
    Ok(None)
}

fn add_check(tx: &Transaction<'_>, op: &Op, text: &str) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO checks (op_id, issue_id, text, hlc, done, removed)
         VALUES (?1, ?2, ?3, ?4,
           coalesce((SELECT present FROM field_versions
                     WHERE issue_id = ?2 AND field = ?5 AND elem = ?7), 0),
           coalesce((SELECT present FROM field_versions
                     WHERE issue_id = ?2 AND field = ?6 AND elem = ?7), 0))",
        params![
            op.op_id.as_bytes(),
            op.subject.as_bytes(),
            text,
            sql_int(op.hlc.raw())?,
            CHECK_DONE_FIELD,
            CHECKS_FIELD,
            op.op_id.to_string(),
        ],
    )?;
    // The text of an edit that replayed before it.
    let edit: Option<String> = tx
        .query_row(
            "SELECT o.payload FROM field_versions v JOIN ops o ON o.op_id = v.op_id
             WHERE v.issue_id = ?1 AND v.field = ?2 AND v.elem = ?3",
            params![
                op.subject.as_bytes(),
                CHECK_TEXT_FIELD,
                op.op_id.to_string()
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = edit else {
        return Ok(());
    };
    let Change::EditCheck { text, .. } =
        crate::logged(&format!("the edit of Check {}", op.op_id), &payload)?
    else {
        return Err(StoreError::Corrupt(format!(
            "the edit of Check {} is no edit",
            op.op_id
        )));
    };
    tx.execute(
        "UPDATE checks SET text = ?1 WHERE op_id = ?2",
        params![text, op.op_id.as_bytes()],
    )?;
    Ok(())
}

fn add_gate(tx: &Transaction<'_>, op: &Op, gate: &Gate) -> Result<(), StoreError> {
    let (kind, until_ms, of) = match gate {
        Gate::Timer { until_ms } => ("timer", Some(*until_ms), None),
        Gate::Human { of } => ("human", None, Some(of.as_str())),
    };
    // A lift replayed before the Gate is taken on arrival.
    tx.execute(
        "INSERT INTO gates (op_id, issue_id, type, until_ms, of, hlc, lifted)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6,
           coalesce((SELECT present FROM field_versions
                     WHERE issue_id = ?2 AND field = ?7 AND elem = ?8), 0))",
        params![
            op.op_id.as_bytes(),
            op.subject.as_bytes(),
            kind,
            until_ms,
            of,
            sql_int(op.hlc.raw())?,
            tm_core::gate::FIELD,
            op.op_id.to_string(),
        ],
    )?;
    derive_waiting_on(tx, op.subject)
}

/// Sets `waiting_on`, its only writer, so it reads the same whatever order
/// its sources replay in (ADR 0023): whom the newest unlifted human Gate
/// waits on, else the value of the `waiting_on` field write that wins the
/// merge rule, which a question asked before Gates left, else none.
fn derive_waiting_on(tx: &Transaction<'_>, issue_id: Uuid) -> Result<(), StoreError> {
    let of: Option<String> = tx
        .query_row(
            "SELECT of FROM gates WHERE issue_id = ?1 AND type = 'human' AND NOT lifted
             ORDER BY hlc DESC, op_id DESC LIMIT 1",
            [issue_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let value = match of {
        Some(of) => Json::from(of),
        None => field_written(tx, issue_id)?,
    };
    write_target(tx, issue_id, WAITING_ON, target(WAITING_ON, &value)?)
}

/// The value the winning `waiting_on` field write set; null when none did.
pub(crate) fn field_written(tx: &Connection, issue_id: Uuid) -> Result<Json, StoreError> {
    let winner: Option<Option<String>> = tx
        .query_row(
            "SELECT o.payload FROM field_versions v LEFT JOIN ops o ON o.op_id = v.op_id
             WHERE v.issue_id = ?1 AND v.field = ?2 AND v.elem = ''",
            params![issue_id.as_bytes(), WAITING_ON],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = winner else {
        return Ok(Json::Null);
    };
    let corrupt = |what: &str| {
        StoreError::Corrupt(format!(
            "the winning waiting_on write of {issue_id} {what}; tm rebuild builds it again"
        ))
    };
    let payload = payload.ok_or_else(|| corrupt("is not in the log"))?;
    match crate::logged(
        &format!("the winning waiting_on write of {issue_id}"),
        &payload,
    )? {
        Change::SetField { value, .. } => Ok(value),
        _ => Err(corrupt("sets no field")),
    }
}

/// Why a lift does not apply, when it names another Issue's Gate.
fn lift_gate(
    tx: &Transaction<'_>,
    op: &Op,
    (gate, lifted): (Uuid, bool),
    version: &Version,
) -> Result<Option<String>, StoreError> {
    let on: Option<Vec<u8>> = tx
        .query_row(
            "SELECT issue_id FROM ops WHERE op_id = ?1",
            [gate.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    if on.is_some_and(|on| on != op.subject.as_bytes()) {
        return Ok(Some(format!("Gate {gate} is on another Issue")));
    }
    let elem = gate.to_string();
    if !wins(tx, op.subject, tm_core::gate::FIELD, &elem, version)? {
        return Ok(None);
    }
    record(tx, op.subject, tm_core::gate::FIELD, &elem, lifted, version)?;
    tx.execute(
        "UPDATE gates SET lifted = ?1 WHERE op_id = ?2 AND issue_id = ?3",
        params![lifted, gate.as_bytes(), op.subject.as_bytes()],
    )?;
    derive_waiting_on(tx, op.subject)?;
    Ok(None)
}

/// Sets Check `check`'s `column` if this operation wins `field`. The state
/// is recorded even before the Check replays, which takes it on arrival.
fn check_state(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    (field, column): (&str, &str),
    check: Uuid,
    (present, value): (bool, SqlValue),
    version: &Version,
) -> Result<(), StoreError> {
    let elem = check.to_string();
    if !wins(tx, issue_id, field, &elem, version)? {
        return Ok(());
    }
    record(tx, issue_id, field, &elem, present, version)?;
    tx.execute(
        &format!("UPDATE checks SET {column} = ?1 WHERE op_id = ?2 AND issue_id = ?3"),
        params![value, check.as_bytes(), issue_id.as_bytes()],
    )?;
    Ok(())
}

/// The latest edit by the merge rule gives a comment its text; why it does
/// not apply, when [`crate::validate::not_editable`] says so.
fn edit_comment(
    tx: &Transaction<'_>,
    op: &Op,
    (comment, body): (Uuid, &str),
    site: Option<Site>,
    version: &Version,
) -> Result<Option<String>, StoreError> {
    if let Some(reason) = crate::validate::not_editable(tx, op.subject, comment)? {
        return Ok(Some(reason));
    }
    crate::notifications::edit(tx, op, site, (comment, body))?;
    let elem = comment.to_string();
    if !wins(tx, op.subject, COMMENT_BODY_FIELD, &elem, version)? {
        return Ok(None);
    }
    record(tx, op.subject, COMMENT_BODY_FIELD, &elem, true, version)?;
    tx.execute(
        "UPDATE comments SET body = ?1, edited_ms = ?2 WHERE op_id = ?3 AND issue_id = ?4",
        params![body, op.utc_ms, comment.as_bytes(), op.subject.as_bytes()],
    )?;
    Ok(None)
}

/// Labels compare without case. Writes already store them lowercased; this
/// applies the same rule to an operation logged before that rule, keeping the
/// spelling it was written with as its display form.
pub(crate) fn label_key(
    field: &str,
    elem: &str,
    display: Option<String>,
) -> (String, Option<String>) {
    if field != "labels" {
        return (elem.to_owned(), display);
    }
    let key = elem.trim().to_lowercase();
    let display = display.or_else(|| (key != elem).then(|| elem.trim().to_owned()));
    (key, display)
}

fn create(
    tx: &Transaction<'_>,
    op: &Op,
    assigned_key: Option<&str>,
) -> Result<Option<String>, StoreError> {
    if issue_project(tx, op.subject)?.is_some() {
        return Err(StoreError::DuplicateIssue(op.subject));
    }
    tx.execute(
        "INSERT INTO issues (id, project, created_hlc, reporter, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![
            op.subject.as_bytes(),
            op.project.to_string(),
            sql_int(op.hlc.raw())?,
            op.actor,
            op.utc_ms,
        ],
    )?;
    match assigned_key {
        Some(key) => Ok(project::record_key(tx, key, op.subject, op.project)?
            .map(|reason| format!("applied without its Key: {reason}"))),
        None => Ok(None),
    }
}

/// `display` is how the element shows when it differs from `elem`.
fn set_member(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    field: &str,
    elem: &str,
    present: bool,
    display: Option<&str>,
    version: &Version,
) -> Result<(), StoreError> {
    if !wins(tx, issue_id, field, elem, version)? {
        return Ok(());
    }
    record(tx, issue_id, field, elem, present, version)?;
    if present {
        tx.execute(
            "INSERT OR REPLACE INTO set_members (issue_id, field, elem, display)
             VALUES (?1, ?2, ?3, ?4)",
            params![issue_id.as_bytes(), field, elem, display],
        )?;
    } else {
        tx.execute(
            "DELETE FROM set_members WHERE issue_id = ?1 AND field = ?2 AND elem = ?3",
            params![issue_id.as_bytes(), field, elem],
        )?;
    }
    Ok(())
}

/// Neither cycles nor the target are checked: a merge can make a cycle (ADR
/// 0009), and a target in another Project's chain can replay after the Link.
fn link(
    tx: &Transaction<'_>,
    source: Uuid,
    link_type: &str,
    target: Uuid,
    present: bool,
    version: &Version,
) -> Result<(), StoreError> {
    let invalid = |reason: &str| StoreError::Invalid {
        field: "link".into(),
        reason: reason.to_owned(),
        valid: Vec::new(),
    };
    if target == source {
        return Err(invalid("cannot join an Issue to itself"));
    }
    // Only a built-in type is known to be symmetric; replay never reads the Scheme.
    if link::link_type(link_type).is_some_and(|known| known.symmetric) && target < source {
        return Err(invalid("is not filed under its canonical source"));
    }
    let elem = link::elem(link_type, target);
    if !wins(tx, source, link::FIELD, &elem, version)? {
        return Ok(());
    }
    record(tx, source, link::FIELD, &elem, present, version)?;
    if present {
        tx.execute(
            "INSERT INTO links (type, src, dst) VALUES (?1, ?2, ?3)
             ON CONFLICT (type, src, dst) DO NOTHING",
            params![link_type, source.as_bytes(), target.as_bytes()],
        )?;
    } else {
        tx.execute(
            "DELETE FROM links WHERE type = ?1 AND src = ?2 AND dst = ?3",
            params![link_type, source.as_bytes(), target.as_bytes()],
        )?;
    }
    Ok(())
}

/// Where a `set_field` value lands.
enum Target {
    Column(&'static str, SqlValue),
    SchemeValue(Option<String>, Option<f64>),
    ClearSchemeValue,
}

/// The largest integer an `f64` holds exactly.
const MAX_EXACT: u64 = 1 << 53;

/// Built-in fields are columns; every other field is a Scheme field. Values
/// were checked against the Scheme when written, so this only checks that
/// each fits where it is stored.
fn target(field: &str, value: &Json) -> Result<Target, StoreError> {
    let invalid = |reason: &str| StoreError::Invalid {
        field: field.to_owned(),
        reason: reason.to_owned(),
        valid: Vec::new(),
    };
    let text_column = |name: &str| match name {
        "type" => Some("type"),
        "title" => Some("title"),
        "description" => Some("description"),
        "status" => Some("status"),
        "assignee" => Some("assignee"),
        _ => None,
    };
    Ok(match (field, value) {
        (name, Json::String(text)) if text_column(name).is_some() => Target::Column(
            text_column(name).unwrap_or_default(),
            SqlValue::Text(text.clone()),
        ),
        (name, Json::Null) if text_column(name).is_some() => {
            Target::Column(text_column(name).unwrap_or_default(), SqlValue::Null)
        }
        ("priority", Json::String(level)) => {
            let rank = priority_rank(level).ok_or_else(|| invalid("is not a priority level"))?;
            Target::Column("priority", SqlValue::Integer(rank))
        }
        ("priority", Json::Null) => Target::Column("priority", SqlValue::Integer(0)),
        ("parent", Json::String(id)) => {
            let parent = Uuid::parse_str(id).map_err(|_| invalid("is not an Issue id"))?;
            Target::Column("parent_id", SqlValue::Blob(parent.as_bytes().to_vec()))
        }
        ("parent", Json::Null) => Target::Column("parent_id", SqlValue::Null),
        ("archived", Json::Bool(archived)) => {
            Target::Column("archived", SqlValue::Integer(i64::from(*archived)))
        }
        ("archived", Json::Null) => Target::Column("archived", SqlValue::Integer(0)),
        ("shortlist", Json::String(id)) => {
            let list = Uuid::parse_str(id).map_err(|_| invalid("is not a Short-list id"))?;
            Target::Column("shortlist", SqlValue::Blob(list.as_bytes().to_vec()))
        }
        // Held on replay too, so a rank another Replica wrote sorts as ranks do.
        ("shortlist_rank", Json::String(rank)) if tm_core::rank::is_rank(rank) => {
            Target::Column("shortlist_rank", SqlValue::Text(rank.clone()))
        }
        ("shortlist_rank", Json::String(_)) => return Err(invalid("is not a rank")),
        ("shortlist", Json::Null) => Target::Column("shortlist", SqlValue::Null),
        ("shortlist_rank", Json::Null) => Target::Column("shortlist_rank", SqlValue::Null),
        (snooze::FIELD, Json::String(text)) if Snooze::parse(text).is_some() => {
            Target::Column(snooze::FIELD, SqlValue::Text(text.clone()))
        }
        (snooze::FIELD, Json::String(_)) => {
            return Err(invalid("is neither an RFC 3339 time nor activity"));
        }
        (snooze::FIELD, Json::Null) => Target::Column(snooze::FIELD, SqlValue::Null),
        (
            "type"
            | "title"
            | "description"
            | "status"
            | "assignee"
            | "priority"
            | "parent"
            | "archived"
            | "shortlist"
            | "shortlist_rank"
            | snooze::FIELD,
            _,
        ) => return Err(invalid("has the wrong value type")),
        ("key" | "reporter" | "agent" | "claim" | "labels" | "created" | "updated", _) => {
            return Err(invalid("is computed and cannot be set"));
        }
        (_, Json::Null) => Target::ClearSchemeValue,
        (_, Json::String(text)) => Target::SchemeValue(Some(text.clone()), None),
        (_, Json::Number(number)) => {
            let exact = number
                .as_u64()
                .or_else(|| number.as_i64().map(i64::unsigned_abs))
                .is_none_or(|magnitude| magnitude <= MAX_EXACT);
            // A float was already rounded when parsed, so one that reaches 2^53
            // may have been larger.
            #[allow(clippy::cast_precision_loss)]
            let limit = MAX_EXACT as f64;
            let whole_in_range = |n: f64| {
                n.fract() != 0.0
                    || if number.is_f64() {
                        n.abs() < limit
                    } else {
                        n.abs() <= limit
                    }
            };
            let number = number
                .as_f64()
                .filter(|n| exact && whole_in_range(*n))
                .ok_or_else(|| invalid("is too large to store exactly"))?;
            Target::SchemeValue(None, Some(number))
        }
        (_, Json::Bool(flag)) => Target::SchemeValue(None, Some(f64::from(u8::from(*flag)))),
        (_, Json::Array(_) | Json::Object(_)) => {
            return Err(invalid("cannot hold a list or an object"));
        }
    })
}

fn write_target(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    field: &str,
    target: Target,
) -> Result<(), StoreError> {
    match target {
        Target::Column(column, value) => tx.execute(
            &format!("UPDATE issues SET {column} = ?1 WHERE id = ?2"),
            params![value, issue_id.as_bytes()],
        )?,
        Target::SchemeValue(txt, num) => tx.execute(
            "INSERT OR REPLACE INTO field_values (issue_id, field, txt, num)
             VALUES (?1, ?2, ?3, ?4)",
            params![issue_id.as_bytes(), field, txt, num],
        )?,
        Target::ClearSchemeValue => tx.execute(
            "DELETE FROM field_values WHERE issue_id = ?1 AND field = ?2",
            params![issue_id.as_bytes(), field],
        )?,
    };
    Ok(())
}

/// Where each field's winning operation is recorded, by the kind of record:
/// one merge rule, kept per table so Issue rows keep their foreign keys.
#[derive(Clone, Copy)]
pub(crate) enum Versions {
    Issue,
    Shortlist,
    Memory,
    Finding,
}

impl Versions {
    /// The table and its subject column.
    pub(crate) const fn table(self) -> (&'static str, &'static str) {
        match self {
            Self::Issue => ("field_versions", "issue_id"),
            Self::Shortlist => ("shortlist_versions", "shortlist_id"),
            Self::Memory => ("memory_versions", "memory_id"),
            Self::Finding => ("finding_versions", "finding_id"),
        }
    }

    const fn records(self) -> &'static str {
        match self {
            Self::Issue => "issues",
            Self::Shortlist => "shortlists",
            Self::Memory => "memories",
            Self::Finding => "findings",
        }
    }

    /// The Project a record of this kind belongs to, if it exists.
    pub(crate) fn project_of(
        self,
        conn: &Connection,
        id: Uuid,
    ) -> Result<Option<ProjectId>, StoreError> {
        let text: Option<String> = conn
            .query_row(
                &format!("SELECT project FROM {} WHERE id = ?1", self.records()),
                [id.as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        text.map(|text| project_from(&text)).transpose()
    }

    /// Inserts the record `op` creates, refused as `duplicate` when one holds
    /// its id.
    pub(crate) fn insert(
        self,
        tx: &Transaction<'_>,
        op: &Op,
        duplicate: StoreError,
    ) -> Result<(), StoreError> {
        if !project::exists(tx, op.project)? {
            return Err(StoreError::UnknownProject(op.project));
        }
        if self.project_of(tx, op.subject)?.is_some() {
            return Err(duplicate);
        }
        tx.execute(
            &format!(
                "INSERT INTO {} (id, project, created_hlc) VALUES (?1, ?2, ?3)",
                self.records()
            ),
            params![
                op.subject.as_bytes(),
                op.project.to_string(),
                sql_int(op.hlc.raw())?
            ],
        )?;
        Ok(())
    }

    /// Refuses `op` unless the record it writes exists in its Project:
    /// `unknown` when none does, `mismatch` given the Project it is in.
    pub(crate) fn owned(
        self,
        tx: &Transaction<'_>,
        op: &Op,
        unknown: StoreError,
        mismatch: impl FnOnce(ProjectId) -> StoreError,
    ) -> Result<(), StoreError> {
        let expected = self.project_of(tx, op.subject)?.ok_or(unknown)?;
        if expected != op.project {
            return Err(mismatch(expected));
        }
        Ok(())
    }
}

fn wins(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    field: &str,
    elem: &str,
    version: &Version,
) -> Result<bool, StoreError> {
    wins_in(tx, Versions::Issue, issue_id, field, elem, version)
}

fn record(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    field: &str,
    elem: &str,
    present: bool,
    version: &Version,
) -> Result<(), StoreError> {
    let subject = (Versions::Issue, issue_id);
    record_in(tx, subject.0, subject.1, (field, elem), present, version)
}

pub(crate) fn wins_in(
    tx: &Transaction<'_>,
    versions: Versions,
    subject: Uuid,
    field: &str,
    elem: &str,
    version: &Version,
) -> Result<bool, StoreError> {
    let (table, column) = versions.table();
    let current = tx
        .query_row(
            &format!(
                "SELECT hlc, replica_id, op_id, base_seq, server_seq, server_received_ms
                 FROM {table} WHERE {column} = ?1 AND field = ?2 AND elem = ?3"
            ),
            params![subject.as_bytes(), field, elem],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((hlc, replica_id, op_id, base_seq, server_seq, received)) = current else {
        return Ok(true);
    };
    let current = Version {
        hlc: Hlc::from_raw(rust_int(hlc)?),
        replica_id: uuid_from(&replica_id)?,
        op_id: uuid_from(&op_id)?,
        base_seq: rust_int(base_seq)?,
        server_seq: server_seq.map(rust_int).transpose()?,
        server_received_ms: received.map(rust_int).transpose()?,
    };
    Ok(version.beats(&current))
}

pub(crate) fn record_in(
    tx: &Transaction<'_>,
    versions: Versions,
    subject: Uuid,
    (field, elem): (&str, &str),
    present: bool,
    version: &Version,
) -> Result<(), StoreError> {
    let (table, column) = versions.table();
    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO {table}
             ({column}, field, elem, present, op_id, hlc, replica_id, base_seq, server_seq, server_received_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
        ),
        params![
            subject.as_bytes(),
            field,
            elem,
            present,
            version.op_id.as_bytes(),
            sql_int(version.hlc.raw())?,
            version.replica_id.as_bytes(),
            sql_int(version.base_seq)?,
            version.server_seq.map(sql_int).transpose()?,
            version.server_received_ms.map(sql_int).transpose()?,
        ],
    )?;
    Ok(())
}

pub(crate) fn issue_project(
    conn: &Connection,
    issue_id: Uuid,
) -> Result<Option<ProjectId>, StoreError> {
    let text: Option<String> = conn
        .query_row(
            "SELECT project FROM issues WHERE id = ?1",
            [issue_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    text.map(|text| project_from(&text)).transpose()
}

pub(crate) fn project_from(text: &str) -> Result<ProjectId, StoreError> {
    text.parse()
        .map_err(|_| StoreError::Corrupt(format!("{text:?} is not a Project id")))
}

pub(crate) fn sql_int(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value)
        .map_err(|_| StoreError::Corrupt(format!("{value} does not fit an SQLite integer")))
}

pub(crate) fn rust_int(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::Corrupt(format!("negative value {value} where none is allowed")))
}

pub(crate) fn uuid_from(bytes: &[u8]) -> Result<Uuid, StoreError> {
    Uuid::from_slice(bytes)
        .map_err(|_| StoreError::Corrupt(format!("{} bytes where a UUID belongs", bytes.len())))
}
