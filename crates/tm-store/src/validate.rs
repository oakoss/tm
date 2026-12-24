//! Write-time checks against the Scheme. They run only when this Replica
//! writes; replay never consults the Scheme, so a Scheme edit or a merge never
//! makes a stored operation unreadable.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use tm_core::op::{CHECKS_FIELD, COMMENTS_FIELD, question_options};
use tm_core::scheme::{
    Field, FieldType, Scheme, WAITING_ON, Workflow, is_date, is_repo_path, is_url, is_version,
    priority_rank,
};
use tm_core::violation::Violation;
use tm_core::{Actor, Change, Subject};
use uuid::Uuid;

use crate::StoreError;
use crate::apply::uuid_from;
use crate::query::Holding;

/// Who writes a change, and when the operation records it.
pub(crate) struct Writing<'a> {
    pub(crate) actor: &'a Actor,
    pub(crate) project: tm_core::ProjectId,
    pub(crate) at_ms: i64,
    /// An undo writes back what a batch replaced, which may name a list
    /// deleted since; readers hide such a membership (ADR 0016).
    pub(crate) undoing: bool,
    pub(crate) imported: bool,
}

impl Writing<'_> {
    /// An undo restores an earlier state and an import records one reached
    /// elsewhere, so neither is held to the Workflow's transitions or the
    /// Scheme's parent types.
    pub(crate) const fn checks_rules(&self) -> bool {
        !self.undoing && !self.imported
    }
}

/// Refuses a change no import may bring in, checked before anything else
/// about the batch.
pub(crate) fn check_importable(change: &Change) -> Result<(), StoreError> {
    match change.import_refusal() {
        Some(field) => Err(StoreError::Invalid {
            field: field.into(),
            reason: "cannot be imported".into(),
            valid: Vec::new(),
        }),
        None => Ok(()),
    }
}

fn check_set(
    tx: &Transaction<'_>,
    scheme: &Scheme,
    writing: &Writing<'_>,
    issue_id: Uuid,
    (field, value): (String, Value),
) -> Result<Change, StoreError> {
    // A stored value can be cleared even when the Scheme lacks its field or
    // now gives it several values.
    let def = scheme.field(&field);
    if value.is_null()
        && def.is_none_or(|def| def.field_type.is_multi())
        && has_value(tx, issue_id, &field)?
    {
        return Ok(Change::SetField {
            label: def.map_or_else(|| field.clone(), |def| def.label.clone()),
            field,
            value,
            value_label: None,
        });
    }
    let def = settable(scheme, &field)?;
    if def.field_type.is_multi() {
        return Err(invalid(def, "holds several values; add or remove them", []));
    }
    let value_label = match (def.field_type, &value) {
        (FieldType::Shortlist, Value::String(list)) => {
            member_of(tx, scheme, (issue_id, def, list), writing.undoing)?
        }
        _ => check_value(tx, scheme, (issue_id, writing.checks_rules()), def, &value)?,
    };
    Ok(Change::SetField {
        label: def.label.clone(),
        field,
        value,
        value_label,
    })
}

/// A question's options as offered, and an answer or withdrawal only of an
/// open question, a withdrawal only by its asker.
fn check_question(
    tx: &Transaction<'_>,
    actor: &Actor,
    issue_id: Uuid,
    change: Change,
) -> Result<Change, StoreError> {
    let invalid = |field: &str, reason: String| StoreError::Invalid {
        field: field.to_owned(),
        reason,
        valid: Vec::new(),
    };
    if let Change::Ask { body, options } = change {
        let options = question_options(&options).map_err(|reason| invalid("options", reason))?;
        return Ok(Change::Ask { body, options });
    }
    // An answered question stays the latest, so only the wait says it is open.
    let open = if has_value(tx, issue_id, WAITING_ON)? {
        crate::read::open_question(tx, issue_id)?
    } else {
        None
    }
    .ok_or_else(|| invalid(WAITING_ON, "has no open question to settle".into()))?;
    if matches!(change, Change::Withdraw { .. }) && !crate::ask::asked_by(&open, actor) {
        return Err(invalid(
            WAITING_ON,
            "is withdrawn only by whoever asked".into(),
        ));
    }
    Ok(change)
}

/// Checks `change` against its writer, the Scheme and the Issue's current
/// state, and fills in the display labels the operation records.
pub(crate) fn check(
    tx: &Transaction<'_>,
    scheme: &Scheme,
    writing: &Writing<'_>,
    issue_id: Uuid,
    change: Change,
) -> Result<Change, StoreError> {
    check_writer(tx, writing, issue_id, &change)?;
    match change.subject() {
        Subject::Project => return check_project(change),
        Subject::Shortlist => return crate::shortlist::check(tx, issue_id, change),
        Subject::Memory => return crate::memory::check(tx, issue_id, change),
        Subject::Finding => return crate::finding::check(tx, (writing.project, issue_id), change),
        Subject::Review => return Ok(change),
        Subject::Person => {
            crate::people::check(writing.actor, issue_id)?;
            return Ok(change);
        }
        Subject::Notification => {
            crate::notifications::check(tx, writing.actor, issue_id, &change)?;
            return Ok(change);
        }
        Subject::Issue => {}
    }
    if !matches!(change, Change::Create) && !exists(tx, issue_id)? {
        return Err(StoreError::UnknownIssue(issue_id));
    }
    match change {
        Change::Create | Change::Comment { .. } | Change::PassedClaim { .. } => Ok(change),
        Change::Ask { .. } | Change::Answer { .. } | Change::Withdraw { .. } => {
            check_question(tx, writing.actor, issue_id, change)
        }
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
            check_set(tx, scheme, writing, issue_id, (field, value))
        }
        Change::Add { field, elem, .. } => {
            let (def, elem, elem_label) = member(scheme, &field, &elem)?;
            Ok(Change::Add {
                field,
                label: def.label.clone(),
                elem,
                elem_label,
            })
        }
        // At the time the operation records, so replay reaches the same verdict.
        Change::Claim { action } => {
            crate::claim::check(tx, issue_id, &action, (writing.actor, writing.at_ms))?;
            Ok(Change::Claim { action })
        }
        Change::Retract { comment, retracted } => {
            comment_author(tx, issue_id, comment)?;
            Ok(Change::Retract { comment, retracted })
        }
        Change::EditComment { comment, body } => {
            check_edit(tx, issue_id, comment, &body)?;
            Ok(Change::EditComment { comment, body })
        }
        change @ (Change::AddCheck { .. }
        | Change::TickCheck { .. }
        | Change::EditCheck { .. }
        | Change::RemoveCheck { .. }
        | Change::AddGate { .. }
        | Change::LiftGate { .. }) => check_check(tx, issue_id, change),
        Change::Link {
            link_type,
            target,
            present,
        } => {
            check_link(tx, scheme, (issue_id, &link_type, target), present)?;
            Ok(Change::Link {
                link_type,
                target,
                present,
            })
        }
        Change::Remove { field, elem, .. } => check_remove(tx, scheme, issue_id, (field, elem)),
    }
}

/// A held element can be removed even when the Scheme does not allow it.
fn check_remove(
    tx: &Transaction<'_>,
    scheme: &Scheme,
    issue_id: Uuid,
    (field, elem): (String, String),
) -> Result<Change, StoreError> {
    let def = scheme.field(&field);
    let stored = match def.map(|def| def.field_type) {
        Some(FieldType::Labels) => elem.trim().to_lowercase(),
        _ => elem.clone(),
    };
    if let Some(present) = stored_member(tx, issue_id, &field, &stored)? {
        return Ok(Change::Remove {
            label: def.map_or_else(|| field.clone(), |def| def.label.clone()),
            field,
            elem: stored,
            elem_label: present.display,
        });
    }
    let (def, elem, elem_label) = member(scheme, &field, &elem)?;
    Ok(Change::Remove {
        field,
        label: def.label.clone(),
        elem,
        elem_label,
    })
}

/// Who wrote comment `comment` on `issue_id`, and the human it was written
/// for, if an Agent wrote it.
fn comment_author(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    comment: Uuid,
) -> Result<(String, Option<String>), StoreError> {
    tx.query_row(
        "SELECT c.actor, o.on_behalf_of FROM comments c JOIN ops o ON o.op_id = c.op_id
         WHERE c.op_id = ?1 AND c.issue_id = ?2",
        params![comment.as_bytes(), issue_id.as_bytes()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .ok_or_else(|| StoreError::Invalid {
        field: COMMENTS_FIELD.into(),
        reason: format!("Issue {issue_id} has no comment {comment}"),
        valid: Vec::new(),
    })
}

/// A new Check needs text; a tick, removal or lift names a Check or Gate on
/// this Issue.
fn check_check(tx: &Transaction<'_>, issue_id: Uuid, change: Change) -> Result<Change, StoreError> {
    let check = match &change {
        Change::AddCheck { text } | Change::EditCheck { text, .. } if text.trim().is_empty() => {
            return Err(StoreError::Invalid {
                field: CHECKS_FIELD.into(),
                reason: "a Check needs text".into(),
                valid: Vec::new(),
            });
        }
        Change::AddGate {
            gate: tm_core::gate::Gate::Human { of },
        } if of.trim().is_empty() => {
            return Err(StoreError::Invalid {
                field: WAITING_ON.into(),
                reason: "names no one to answer".into(),
                valid: Vec::new(),
            });
        }
        Change::AddGate {
            gate: tm_core::gate::Gate::Human { of },
        } => {
            return Ok(Change::AddGate {
                gate: tm_core::gate::Gate::Human {
                    of: of.trim().to_owned(),
                },
            });
        }
        Change::AddGate {
            gate: tm_core::gate::Gate::Timer { until_ms },
        } if *until_ms <= 0 => {
            return Err(StoreError::Invalid {
                field: tm_core::gate::FIELD.into(),
                reason: "a timer needs a time after 1970".into(),
                valid: Vec::new(),
            });
        }
        Change::AddCheck { .. } | Change::AddGate { .. } => return Ok(change),
        Change::LiftGate { gate, .. } => {
            check_gate(tx, issue_id, *gate)?;
            return Ok(change);
        }
        Change::TickCheck { check, .. }
        | Change::EditCheck { check, .. }
        | Change::RemoveCheck { check, .. } => *check,
        other => unreachable!("{} is no Check operation", other.kind()),
    };
    let found = tx
        .query_row(
            "SELECT 1 FROM checks WHERE op_id = ?1 AND issue_id = ?2",
            params![check.as_bytes(), issue_id.as_bytes()],
            |_| Ok(()),
        )
        .optional()?;
    found.ok_or_else(|| StoreError::Invalid {
        field: CHECKS_FIELD.into(),
        reason: format!("Issue {issue_id} has no Check {check}"),
        valid: Vec::new(),
    })?;
    Ok(change)
}

fn check_gate(tx: &Transaction<'_>, issue_id: Uuid, gate: Uuid) -> Result<(), StoreError> {
    let found = tx
        .query_row(
            "SELECT 1 FROM gates WHERE op_id = ?1 AND issue_id = ?2",
            params![gate.as_bytes(), issue_id.as_bytes()],
            |_| Ok(()),
        )
        .optional()?;
    found.ok_or_else(|| StoreError::Invalid {
        field: tm_core::gate::FIELD.into(),
        reason: format!("Issue {issue_id} has no Gate {gate}"),
        valid: Vec::new(),
    })
}

/// A comment is edited only to new text. A blank or retracted one is the
/// CLI's to refuse, so undo can restore text an import wrote blank, or
/// under a retraction the same batch undoes.
fn check_edit(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    comment: Uuid,
    body: &str,
) -> Result<(), StoreError> {
    let current: Option<String> = tx
        .query_row(
            "SELECT body FROM comments WHERE op_id = ?1 AND issue_id = ?2",
            params![comment.as_bytes(), issue_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let reason = match not_editable(tx, issue_id, comment)? {
        Some(reason) => reason,
        None if current.as_deref() == Some(body) => {
            "are edited only to new text, and this one already reads so".to_owned()
        }
        None => return Ok(()),
    };
    Err(StoreError::Invalid {
        field: COMMENTS_FIELD.into(),
        reason,
        valid: Vec::new(),
    })
}

/// Why a comment cannot be edited as part of `issue`: it is on another
/// Issue, or it asks, answers or withdraws a question, whose text decides
/// what was chosen. Read from the log, which holds the comment even where
/// replay has not reached it yet; one not logged takes the edit on arrival.
/// Replay applies the same rule, so an edit written here never fails there.
pub(crate) fn not_editable(
    tx: &Transaction<'_>,
    issue: Uuid,
    comment: Uuid,
) -> Result<Option<String>, StoreError> {
    let found: Option<(Vec<u8>, String)> = tx
        .query_row(
            "SELECT issue_id, payload FROM ops WHERE op_id = ?1",
            [comment.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((on, payload)) = found else {
        return Ok(None);
    };
    if on != issue.as_bytes() {
        return Ok(Some(format!("comment {comment} is on another Issue")));
    }
    let change: Change = crate::logged("a logged payload", &payload)?;
    Ok(match change {
        Change::Comment { .. } => None,
        Change::Ask { .. } | Change::Answer { .. } | Change::Withdraw { .. } => Some(
            "that ask, answer or withdraw a question cannot be edited, since their text decides what was chosen"
                .to_owned(),
        ),
        other => Some(format!("{comment} is a {} operation, no comment", other.kind())),
    })
}

/// The rules a change kind sets on who writes it and how.
fn check_writer(
    tx: &Transaction<'_>,
    writing: &Writing<'_>,
    issue_id: Uuid,
    change: &Change,
) -> Result<(), StoreError> {
    match change {
        Change::Claim { action } => crate::claim::check_taker(writing.actor, action),
        Change::Retract { comment, .. } | Change::EditComment { comment, .. } => {
            check_comment_author(tx, issue_id, writing.actor, *comment)
        }
        _ => Ok(()),
    }
}

/// Only a comment's author, or the human an Agent wrote it for, may retract
/// it, bring it back or edit it.
fn check_comment_author(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    writer: &Actor,
    comment: Uuid,
) -> Result<(), StoreError> {
    let (author, for_human) = comment_author(tx, issue_id, comment)?;
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    // Agent names are shared across humans, so the author is the name and
    // the human it wrote for together.
    let is_author = same(&author, writer.name())
        && match (for_human.as_deref(), writer.on_behalf_of()) {
            (None, None) => true,
            (Some(human), Some(writer_human)) => same(human, writer_human),
            _ => false,
        };
    let is_their_human = !writer.is_agent()
        && for_human
            .as_deref()
            .is_some_and(|human| same(human, writer.name()));
    if is_author || is_their_human {
        return Ok(());
    }
    Err(StoreError::Invalid {
        field: COMMENTS_FIELD.into(),
        reason: format!(
            "only {author}{} can retract or edit this comment, not {}",
            for_human.map_or_else(String::new, |human| format!(" or {human}")),
            writer.name()
        ),
        valid: Vec::new(),
    })
}

/// A held Link can be removed whatever its type; any other Link must have a
/// type the Scheme knows, join two existing Issues and, if it holds its target back,
/// close no cycle. Apply checks its canonical source.
fn check_link(
    tx: &Transaction<'_>,
    scheme: &Scheme,
    (source, link_type, target): (Uuid, &str, Uuid),
    present: bool,
) -> Result<(), StoreError> {
    if !present && has_link(tx, link_type, source, target)? {
        return Ok(());
    }
    // Before the cycle check, which would report an Issue joined to itself as a cycle.
    link_shape(scheme, link_type, source, target)?;
    if !exists(tx, target)? {
        return Err(StoreError::UnknownIssue(target));
    }
    let holding = Holding::of(scheme);
    if !present || !holding.all().iter().any(|held| held == link_type) {
        return Ok(());
    }
    // A Link waiting for children is held up by every Issue below its source.
    let goals = if holding.children.iter().any(|held| held == link_type) {
        subtree(tx, source)?
    } else {
        HashSet::from([source])
    };
    if let Some(path) = holding_path(tx, &holding, target, (&goals, None))? {
        return Err(StoreError::Cycle {
            relation: link_type.to_owned(),
            path: closed(source, path).into_iter().map(Into::into).collect(),
        });
    }
    Ok(())
}

/// The cycle a held Link of `link_type` from `source` to `target` closes
/// when `scheme`'s readiness is read, from `source` around and back.
pub(crate) fn held_cycle(
    conn: &Connection,
    scheme: &Scheme,
    (source, link_type, target): (Uuid, &str, Uuid),
    within: &HashSet<Uuid>,
) -> Result<Option<Vec<Uuid>>, StoreError> {
    let holding = Holding::of(scheme);
    if !holding.all().iter().any(|held| held == link_type) || !within.contains(&target) {
        return Ok(None);
    }
    let mut goals = if holding.children.iter().any(|held| held == link_type) {
        subtree(conn, source)?
    } else {
        HashSet::from([source])
    };
    goals.retain(|goal| within.contains(goal));
    Ok(
        holding_path(conn, &holding, target, (&goals, Some(within)))?
            .map(|path| closed(source, path)),
    )
}

/// A cycle a held Link from `source` closes, given the path from its target
/// back to `source` or, for a Link waiting for children, to an Issue below
/// `source`, which is then where the cycle starts and ends.
fn closed(source: Uuid, path: Vec<Uuid>) -> Vec<Uuid> {
    let start = path.last().copied().unwrap_or(source);
    [start].into_iter().chain(path).collect()
}

/// `root` and every Issue below it.
fn subtree(conn: &Connection, root: Uuid) -> Result<HashSet<Uuid>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE sub(id) AS (
           SELECT ?1 UNION SELECT c.id FROM issues c JOIN sub ON c.parent_id = sub.id
         )
         SELECT id FROM sub",
    )?;
    let ids = stmt
        .query_map([root.as_bytes()], |row| row.get::<_, Vec<u8>>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.iter().map(|bytes| uuid_from(bytes)).collect()
}

/// The path from `start` to one of `goals` through the Issues each holds
/// back, both ends included, if one is reachable. An Issue holds back the
/// targets of its own holding Links and of the Links waiting for children
/// from it or any Issue above it.
fn holding_path(
    tx: &Connection,
    holding: &Holding,
    start: Uuid,
    (goals, within): (&HashSet<Uuid>, Option<&HashSet<Uuid>>),
) -> Result<Option<Vec<Uuid>>, StoreError> {
    let direct = holding.direct();
    if holding.children.is_empty()
        && within.is_none()
        && let [goal] = goals.iter().copied().collect::<Vec<_>>()[..]
    {
        return blocking_path(tx, &direct, start, goal);
    }
    let marks = |first: usize, count: usize| {
        (first..first + count)
            .map(|n| format!("?{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (blocks, children) = (direct.len(), holding.children.len());
    let mut next = format!(
        "SELECT dst FROM links WHERE src = ?1 AND type IN ({})",
        marks(2, blocks)
    );
    if children > 0 {
        let _ = write!(
            next,
            " UNION SELECT l.dst FROM links l WHERE l.type IN ({}) AND l.src IN (
               WITH RECURSIVE up(id) AS (
                 SELECT ?1 UNION SELECT i.parent_id FROM issues i JOIN up ON i.id = up.id
                 WHERE i.parent_id IS NOT NULL
               )
               SELECT id FROM up)",
            marks(2 + blocks, children)
        );
    }
    let texts: Vec<String> = direct.into_iter().chain(holding.children.clone()).collect();
    shortest_path(tx, (&next, &texts), start, (goals, within))
}

/// Refuses `parent` for `issue` when it would close a cycle of parents, or
/// one through the Issues a Link waiting for children holds back.
fn parent_cycle(
    tx: &Connection,
    scheme: &Scheme,
    issue: Uuid,
    parent: Uuid,
) -> Result<(), StoreError> {
    if let Some(path) = ancestry_reaches(tx, parent, issue)? {
        return Err(StoreError::Cycle {
            relation: "parent".into(),
            path: [issue].into_iter().chain(path).map(Into::into).collect(),
        });
    }
    if let Some((relation, path)) = parent_closes_holding(tx, scheme, issue, parent)? {
        return Err(StoreError::Cycle {
            relation,
            path: path.into_iter().map(Into::into).collect(),
        });
    }
    Ok(())
}

/// Refuses making `parent` the parent of `issue` when a Link waiting for
/// children from `parent` or above would then wait on `issue`'s subtree
/// while that subtree, through the Issues it holds back, waits on the Link's
/// target: a cycle the ready queue could never empty.
fn parent_closes_holding(
    tx: &Connection,
    scheme: &Scheme,
    issue: Uuid,
    parent: Uuid,
) -> Result<Option<(String, Vec<Uuid>)>, StoreError> {
    let holding = Holding::of(scheme);
    if holding.children.is_empty() {
        return Ok(None);
    }
    let marks = (2..2 + holding.children.len())
        .map(|n| format!("?{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = tx.prepare(&format!(
        "SELECT type, dst FROM links WHERE type IN ({marks}) AND src IN (
           WITH RECURSIVE up(id) AS (
             SELECT ?1 UNION SELECT i.parent_id FROM issues i JOIN up ON i.id = up.id
             WHERE i.parent_id IS NOT NULL
           )
           SELECT id FROM up)"
    ))?;
    let params = std::iter::once(rusqlite::types::Value::Blob(parent.as_bytes().to_vec())).chain(
        holding
            .children
            .iter()
            .map(|t| rusqlite::types::Value::Text(t.clone())),
    );
    let waits = stmt
        .query_map(rusqlite::params_from_iter(params), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let below = subtree(tx, issue)?;
    for (link_type, target) in waits {
        let target = uuid_from(&target)?;
        if let Some(path) = holding_path(tx, &holding, target, (&below, None))? {
            return Ok(Some((link_type, [issue].into_iter().chain(path).collect())));
        }
    }
    Ok(None)
}

/// The Link checks that read no Issue: a type `scheme` knows joining two
/// Issues.
pub(crate) fn link_shape(
    scheme: &Scheme,
    link_type: &str,
    source: Uuid,
    target: Uuid,
) -> Result<(), StoreError> {
    let invalid = |reason: &str, valid: Vec<String>| StoreError::Invalid {
        field: "link".into(),
        reason: reason.to_owned(),
        valid,
    };
    if scheme.link_type(link_type).is_none() {
        return Err(invalid(
            "is not a Link type",
            scheme
                .link_types()
                .iter()
                .map(|t| t.id.to_owned())
                .collect(),
        ));
    }
    if target == source {
        return Err(invalid("cannot join an Issue to itself", Vec::new()));
    }
    Ok(())
}

pub(crate) fn has_link(
    conn: &rusqlite::Connection,
    link_type: &str,
    source: Uuid,
    target: Uuid,
) -> Result<bool, StoreError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM links WHERE type = ?1 AND src = ?2 AND dst = ?3",
            params![link_type, source.as_bytes(), target.as_bytes()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The path through `holding` Links from `start` to `goal`, both included, if
/// `goal` is reachable. Detection is one recursive query; `UNION` on the id
/// alone keeps it finite on a merged cycle, and `CROSS JOIN` pins the join
/// order, without which the planner scanned every Link per step (ADR 0009).
/// The path is walked only after the query finds one.
fn blocking_path(
    tx: &Connection,
    holding: &[String],
    start: Uuid,
    goal: Uuid,
) -> Result<Option<Vec<Uuid>>, StoreError> {
    let types = |first: usize| {
        (first..first + holding.len())
            .map(|n| format!("?{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let ends = [start.as_bytes().to_vec(), goal.as_bytes().to_vec()];
    let reaches = tx
        .query_row(
            &format!(
                "WITH RECURSIVE reach(id) AS (
                   SELECT ?1
                   UNION
                   SELECT l.dst FROM reach r CROSS JOIN links l
                   WHERE l.type IN ({}) AND l.src = r.id
                 )
                 SELECT 1 FROM reach WHERE id = ?2",
                types(3)
            ),
            rusqlite::params_from_iter(
                ends.iter()
                    .map(|end| rusqlite::types::Value::Blob(end.clone()))
                    .chain(
                        holding
                            .iter()
                            .map(|t| rusqlite::types::Value::Text(t.clone())),
                    ),
            ),
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !reaches {
        return Ok(None);
    }
    let next = format!(
        "SELECT dst FROM links WHERE src = ?1 AND type IN ({})",
        types(2)
    );
    shortest_path(tx, (&next, holding), start, (&HashSet::from([goal]), None))?
        .ok_or_else(|| {
            StoreError::Corrupt("a blocks path the recursive query found is missing".into())
        })
        .map(Some)
}

/// The shortest path from `start` to `goal`, both included, following the
/// Issues `next` selects for `?1`, with `texts` bound from `?2`. Visiting
/// each Issue once keeps it finite on a cycle a merge left.
fn shortest_path(
    tx: &Connection,
    (next, texts): (&str, &[String]),
    start: Uuid,
    (goals, within): (&HashSet<Uuid>, Option<&HashSet<Uuid>>),
) -> Result<Option<Vec<Uuid>>, StoreError> {
    let mut stmt = tx.prepare(next)?;
    let mut came_from = HashMap::from([(start, start)]);
    let mut queue = VecDeque::from([start]);
    while let Some(at) = queue.pop_front() {
        if goals.contains(&at) {
            let mut path = vec![at];
            let mut step = at;
            while step != start {
                step = came_from[&step];
                path.push(step);
            }
            path.reverse();
            return Ok(Some(path));
        }
        let params = std::iter::once(rusqlite::types::Value::Blob(at.as_bytes().to_vec())).chain(
            texts
                .iter()
                .map(|t| rusqlite::types::Value::Text(t.clone())),
        );
        let ids = stmt
            .query_map(rusqlite::params_from_iter(params), |row| {
                row.get::<_, Vec<u8>>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for bytes in ids {
            let id = uuid_from(&bytes)?;
            if within.is_some_and(|within| !within.contains(&id)) {
                continue;
            }
            if let Entry::Vacant(entry) = came_from.entry(id) {
                entry.insert(at);
                queue.push_back(id);
            }
        }
    }
    Ok(None)
}

/// Project names must not be blank. Key spelling is checked with the
/// operation format, and whether a key is free when the operation applies.
fn check_project(change: Change) -> Result<Change, StoreError> {
    let invalid = |field: &str, reason: &str| StoreError::Invalid {
        field: field.to_owned(),
        reason: reason.to_owned(),
        valid: Vec::new(),
    };
    let name_ok = |name: &str| !name.trim().is_empty();
    match change {
        Change::CreateProject { key, name } => {
            if !name_ok(&name) {
                return Err(invalid("name", "cannot be blank"));
            }
            Ok(Change::CreateProject { key, name })
        }
        Change::RenameProject { key, name } => {
            if key.is_none() && name.is_none() {
                return Err(invalid("key", "or a name is needed to rename a Project"));
            }
            if name.as_deref().is_some_and(|name| !name_ok(name)) {
                return Err(invalid("name", "cannot be blank"));
            }
            Ok(Change::RenameProject { key, name })
        }
        _ => unreachable!("only Project kinds reach here"),
    }
}

/// A set element an Issue holds, with the display form it was added with.
struct Present {
    display: Option<String>,
}

fn stored_member(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    field: &str,
    elem: &str,
) -> Result<Option<Present>, StoreError> {
    Ok(tx
        .query_row(
            "SELECT display FROM set_members WHERE issue_id = ?1 AND field = ?2 AND elem = ?3",
            params![issue_id.as_bytes(), field, elem],
            |row| {
                Ok(Present {
                    display: row.get(0)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn has_value(tx: &Connection, issue_id: Uuid, field: &str) -> Result<bool, StoreError> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM field_values WHERE issue_id = ?1 AND field = ?2",
            params![issue_id.as_bytes(), field],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The Issue's type and its Violations as stored, with `cleared` read as
/// holding nothing; none for an Issue that does not exist yet.
pub(crate) fn violations(
    tx: &Connection,
    scheme: &Scheme,
    issue_id: Uuid,
    cleared: Option<&str>,
) -> Result<(Option<String>, Vec<Violation>), StoreError> {
    let Some(view) = crate::read::unkeyed(tx, scheme, issue_id)? else {
        return Ok((None, Vec::new()));
    };
    let found = view.judged(scheme, cleared);
    Ok((view.issue_type().map(str::to_owned), found))
}

/// The field `name` names, if a write may set it.
///
/// # Errors
///
/// [`StoreError::UnknownField`], or [`StoreError::Invalid`] for a computed field.
pub fn settable<'a>(scheme: &'a Scheme, name: &str) -> Result<&'a Field, StoreError> {
    let def = scheme.field(name).ok_or_else(|| StoreError::UnknownField {
        field: name.to_owned(),
        valid: scheme
            .fields
            .iter()
            .filter(|field| !field.derived)
            .map(|field| field.name.clone())
            .collect(),
    })?;
    if def.derived {
        return Err(invalid(def, "is computed and cannot be set", []));
    }
    Ok(def)
}

/// Checks a set element and returns its stored form and display label. Labels
/// compare without case, so they are stored lowercased and keep the spelling
/// they were written with as their display form.
fn member<'a>(
    scheme: &'a Scheme,
    field: &str,
    elem: &str,
) -> Result<(&'a Field, String, Option<String>), StoreError> {
    let def = settable(scheme, field)?;
    match def.field_type {
        FieldType::Labels => {
            let written = elem.trim();
            if written.is_empty() {
                return Err(invalid(def, "cannot hold an empty label", []));
            }
            if written.chars().any(char::is_control) {
                return Err(invalid(def, "cannot hold control characters", []));
            }
            let stored = written.to_lowercase();
            let display = (stored != written).then(|| written.to_owned());
            Ok((def, stored, display))
        }
        FieldType::MultiSelect => {
            let choice = def
                .option(elem)
                .ok_or_else(|| invalid(def, "has no such option", option_ids(def)))?;
            Ok((def, elem.to_owned(), Some(choice.label.clone())))
        }
        FieldType::FilePaths if is_repo_path(elem) => Ok((def, elem.to_owned(), None)),
        FieldType::FilePaths => Err(invalid(
            def,
            "is not a path relative to the repo root, written with / and no ..",
            [],
        )),
        _ => Err(invalid(def, "holds one value; set it", [])),
    }
}

/// The refusal of a move from `from` to `to`, a Status of `workflow`, when
/// the Workflow does not allow it, naming the moves it does.
#[must_use]
pub fn refused_move(workflow: &Workflow, from: Option<&str>, to: &str) -> Option<StoreError> {
    let from = from.filter(|from| !workflow.allows(Some(from), to))?;
    let allowed: Vec<String> = workflow
        .moves_from(Some(from))
        .into_iter()
        .map(|status| status.id.clone())
        .collect();
    let reason = if allowed.is_empty() {
        format!("cannot leave {from}, which its Workflow makes final")
    } else {
        format!("cannot go from {from} to {to}")
    };
    Some(StoreError::Invalid {
        field: "status".into(),
        reason,
        valid: allowed,
    })
}

fn check_value(
    tx: &Transaction<'_>,
    scheme: &Scheme,
    (issue_id, checks_moves): (Uuid, bool),
    def: &Field,
    value: &Value,
) -> Result<Option<String>, StoreError> {
    let text = || value.as_str().filter(|text| !text.trim().is_empty());
    match (def.field_type, value) {
        // Applying refuses a malformed rank, on replay as on a write.
        (_, Value::Null)
        | (FieldType::Number, Value::Number(_))
        | (FieldType::Boolean, Value::Bool(_))
        | (FieldType::Rank, Value::String(_)) => Ok(None),
        (FieldType::IssueType, Value::String(id)) => {
            let issue_type = scheme
                .issue_type(id)
                .ok_or_else(|| invalid(def, "is not a type", scheme.type_ids()))?;
            let workflow = scheme
                .workflow(id)
                .ok_or_else(|| invalid(def, "has no Workflow in the Scheme", []))?;
            // Refused only when a valid Status would become invalid, so an Issue
            // whose type and Status are both unknown can be repaired by its type.
            if let Some(status) = current(tx, issue_id, "status")? {
                let valid_now = current(tx, issue_id, "type")?
                    .and_then(|current_type| scheme.workflow(&current_type))
                    .is_some_and(|current| current.status(&status).is_some());
                if valid_now && workflow.status(&status).is_none() {
                    return Err(invalid(
                        def,
                        "would leave the current Status outside the type's Workflow",
                        [],
                    ));
                }
            }
            Ok(Some(issue_type.label.clone()))
        }
        (FieldType::Status, Value::String(id)) => {
            let issue_type = current(tx, issue_id, "type")?
                .ok_or_else(|| invalid(def, "needs the Issue's type to be set first", []))?;
            let workflow = scheme.workflow(&issue_type).ok_or_else(|| {
                invalid(
                    def,
                    "needs a type the Scheme defines; set the type first",
                    [],
                )
            })?;
            let Some(status) = workflow.status(id) else {
                return Err(invalid(
                    def,
                    &format!("{id} is not a Status of type {issue_type}"),
                    workflow.statuses.iter().map(|status| status.id.clone()),
                ));
            };
            if checks_moves
                && let Some(refused) =
                    refused_move(workflow, current(tx, issue_id, "status")?.as_deref(), id)
            {
                return Err(refused);
            }
            Ok(Some(status.label.clone()))
        }
        (FieldType::Priority, Value::String(id)) => scheme
            .priority(id)
            .filter(|_| priority_rank(id).is_some())
            .map(|level| Some(level.label.clone()))
            .ok_or_else(|| {
                invalid(
                    def,
                    "is not a priority level",
                    scheme.priorities.iter().map(|level| level.id.clone()),
                )
            }),
        (FieldType::SingleSelect, Value::String(id)) => def
            .option(id)
            .map(|choice| Some(choice.label.clone()))
            .ok_or_else(|| invalid(def, "has no such option", option_ids(def))),
        (FieldType::Text | FieldType::RichText | FieldType::Person, Value::String(_)) => text()
            .map(|_| None)
            .ok_or_else(|| invalid(def, "cannot be blank", [])),
        (FieldType::IssueReference, Value::String(id)) => {
            let target = Uuid::parse_str(id).map_err(|_| invalid(def, "is not an Issue id", []))?;
            if target == issue_id {
                return Err(invalid(def, "cannot refer to the Issue itself", []));
            }
            if !exists(tx, target)? {
                return Err(StoreError::UnknownIssue(target));
            }
            if def.name == "parent" {
                parent_cycle(tx, scheme, issue_id, target)?;
            }
            Ok(None)
        }
        (FieldType::Snooze, Value::String(text)) => tm_core::snooze::Snooze::parse(text)
            .map(|_| None)
            .ok_or_else(|| invalid(def, "is neither an RFC 3339 time nor activity", [])),
        (FieldType::Version | FieldType::Url, Value::String(text)) => shaped(def, text),
        (FieldType::Date, Value::String(date)) if is_date(date) => Ok(None),
        (FieldType::Date, Value::String(_)) => {
            Err(invalid(def, "is not a date written YYYY-MM-DD", []))
        }
        (FieldType::Datetime, Value::String(time)) => time
            .parse::<jiff::Timestamp>()
            .map(|_| None)
            .map_err(|_| invalid(def, "is not an RFC 3339 timestamp", [])),
        _ => Err(invalid(def, "has the wrong value type", [])),
    }
}

/// Refuses a version or URL not in the shape its type holds.
fn shaped(def: &Field, text: &str) -> Result<Option<String>, StoreError> {
    let (fits, reason) = match def.field_type {
        FieldType::Version => (
            is_version(text),
            "is not a semantic version such as 1.2.0 or 2.0.0-rc.1",
        ),
        _ => (is_url(text), "is not an http or https URL"),
    };
    if fits {
        Ok(None)
    } else {
        Err(invalid(def, reason, []))
    }
}

/// A list an Issue may join: a live one in its Project, while the Issue is
/// not finished, since finishing takes it off. An undo may write back what a
/// batch replaced: a list deleted since, which readers hide, or a finished
/// Issue's place. The list's name is the value's label, so history reads
/// after a rename.
fn member_of(
    tx: &Transaction<'_>,
    scheme: &Scheme,
    (issue_id, def, id): (Uuid, &Field, &str),
    undoing: bool,
) -> Result<Option<String>, StoreError> {
    let list = Uuid::parse_str(id).map_err(|_| invalid(def, "is not a Short-list id", []))?;
    let read = crate::shortlist::read(tx, list)?
        .filter(|read| undoing || !read.deleted)
        .ok_or(StoreError::UnknownShortlist(list))?;
    if crate::apply::issue_project(tx, issue_id)? != Some(read.project) {
        return Err(invalid(def, "is a Short-list in another Project", []));
    }
    if !undoing && crate::shortlist::finished(tx, scheme, issue_id)? {
        return Err(invalid(def, "cannot take a done or cancelled Issue", []));
    }
    Ok(read.name)
}

/// The parent chain from `start` up to `goal`, both included, if `goal` is an
/// ancestor of `start`. Stops at a cycle a merge left among the ancestors.
fn ancestry_reaches(
    tx: &Connection,
    start: Uuid,
    goal: Uuid,
) -> Result<Option<Vec<Uuid>>, StoreError> {
    shortest_path(
        tx,
        (
            "SELECT parent_id FROM issues WHERE id = ?1 AND parent_id IS NOT NULL",
            &[],
        ),
        start,
        (&HashSet::from([goal]), None),
    )
}

/// Refuses `parent` for `issue` as writing it would: the Issue itself, one
/// of its descendants, or a parent that closes a cycle of held Links.
pub(crate) fn parent_allowed(
    conn: &Connection,
    scheme: &Scheme,
    issue: Uuid,
    parent: Uuid,
) -> Result<(), StoreError> {
    if parent == issue {
        return Err(StoreError::Invalid {
            field: "parent".into(),
            reason: "cannot refer to the Issue itself".into(),
            valid: Vec::new(),
        });
    }
    parent_cycle(conn, scheme, issue, parent)
}

fn current(
    tx: &Transaction<'_>,
    issue_id: Uuid,
    column: &str,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_row(
            &format!("SELECT {column} FROM issues WHERE id = ?1"),
            [issue_id.as_bytes()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

fn exists(tx: &Transaction<'_>, issue_id: Uuid) -> Result<bool, StoreError> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM issues WHERE id = ?1",
            [issue_id.as_bytes()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn option_ids(def: &Field) -> Vec<String> {
    def.options.iter().map(|choice| choice.id.clone()).collect()
}

fn invalid(def: &Field, reason: &str, valid: impl IntoIterator<Item = String>) -> StoreError {
    StoreError::Invalid {
        field: def.name.clone(),
        reason: reason.to_owned(),
        valid: valid.into_iter().collect(),
    }
}
