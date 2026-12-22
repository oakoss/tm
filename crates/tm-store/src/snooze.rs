//! Snoozing an Issue, and ending its snooze when it leaves todo, whatever
//! moves it.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use tm_core::op::ClaimAction;
use tm_core::scheme::Category;
use tm_core::snooze::{FIELD, Snooze};
use tm_core::{Actor, Change, Hlc, Op};
use uuid::Uuid;

use crate::apply::{Version, uuid_from};
use crate::{Draft, Provenance, Schemes, Store, StoreError, Written, read, rust_int, sql_int};

impl Store {
    /// Snoozes `issue`, replacing any snooze it has, or with `None` ends the
    /// one it has; nothing is written when there is none to end.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] for a snooze of an Issue that is archived or
    /// not in todo, or as [`Store::append_all`].
    pub fn snooze(
        &mut self,
        actor: &Actor,
        issue: Uuid,
        snooze: Option<Snooze>,
    ) -> Result<Written<Vec<Op>>, StoreError> {
        let (schemes, actor) = (self.schemes.clone(), actor.clone());
        self.append_with(Vec::new(), |tx, _| {
            let scheme = schemes.of_issue(tx, issue)?;
            let view = read::unkeyed(tx, scheme, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
            let value = if let Some(snooze) = snooze {
                refuse_unsnoozable(&view)?;
                snooze.to_string().into()
            } else if view.fields.contains_key(FIELD) {
                serde_json::Value::Null
            } else {
                return Ok(Vec::new());
            };
            Ok(vec![Draft {
                actor,
                project: view.project,
                subject: issue,
                change: crate::set(FIELD, value),
            }])
        })
    }
}

fn refuse_unsnoozable(view: &read::IssueView) -> Result<(), StoreError> {
    let status = view.fields.get("status").and_then(|status| status.as_str());
    match status {
        _ if view.archived() => Err(not_todo("archived")),
        _ if view.in_todo() => Ok(()),
        status => Err(not_todo(status.unwrap_or("without a Status"))),
    }
}

pub(crate) fn not_todo(state: &str) -> StoreError {
    StoreError::Invalid {
        field: FIELD.into(),
        reason: format!("holds back todo work only, and the Issue is {state}"),
        valid: Vec::new(),
    }
}

/// `drafts` with each snooze after the rest, which would otherwise be the
/// activity that ends it.
pub(crate) fn last<T>(mut drafts: Vec<(Draft, T)>) -> Vec<(Draft, T)> {
    drafts.sort_by_key(|(draft, _)| draft.change.field() == Some(FIELD));
    drafts
}

/// The one Claim write that is no activity.
pub(crate) const fn is_renewal(action: &ClaimAction) -> bool {
    matches!(action, ClaimAction::Renew { .. })
}

pub(crate) enum Own<'a> {
    Batches(&'a BTreeSet<Uuid>),
    /// Any import's, as a refused one leaves writes for the next to finish.
    Imports,
}

/// Whether anything but `own` happened to `issue` after `since`.
pub(crate) fn active_since(
    conn: &Connection,
    issue: Uuid,
    since: Hlc,
    own: &Own<'_>,
) -> Result<bool, StoreError> {
    // A capped clock is never past the raw one, so none is missed here.
    let mut stmt = conn.prepare_cached(
        "SELECT o.hlc, o.replica_id, o.op_id, o.base_seq, o.server_seq, o.server_received_ms,
                o.payload, b.batch, o.source IS NOT NULL
         FROM ops o LEFT JOIN op_batches b ON b.op_id = o.op_id
         WHERE o.issue_id = ?1 AND o.hlc > ?2
           AND o.op_id NOT IN (SELECT op_id FROM unapplied)",
    )?;
    let mut rows = stmt.query(params![issue.as_bytes(), sql_int(since.raw())?])?;
    while let Some(row) = rows.next()? {
        let ours = match own {
            Own::Imports => row.get(8)?,
            Own::Batches(own) => {
                let batch: Option<Vec<u8>> = row.get(7)?;
                let batch = batch.map(|id| uuid_from(&id)).transpose()?;
                batch.is_some_and(|batch| own.contains(&batch))
            }
        };
        let renewal = matches!(
            serde_json::from_str(&row.get::<_, String>(6)?),
            Ok(Change::Claim { action }) if is_renewal(&action)
        );
        if !ours && !renewal && Version::from_row(row, 0)?.rank().0 > since {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether imports alone ended `issue`'s snooze until activity.
pub(crate) fn ended_by_import(conn: &Connection, issue: Uuid) -> Result<bool, StoreError> {
    let set: Option<i64> = conn
        .query_row(
            "SELECT snooze_hlc FROM issues
             WHERE id = ?1 AND snooze = 'activity' AND active_hlc > snooze_hlc",
            [issue.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(set) = set else { return Ok(false) };
    let since = Hlc::from_raw(rust_int(set)?);
    Ok(!active_since(conn, issue, since, &Own::Imports)?)
}

/// The writes that clear the snooze of each Issue `ops` left outside todo.
pub(crate) fn clearing(
    tx: &Transaction<'_>,
    schemes: &Schemes,
    ops: &[Op],
) -> Result<Vec<(Draft, Option<Provenance>)>, StoreError> {
    let mut written: BTreeMap<Uuid, &Op> = BTreeMap::new();
    for op in ops {
        if let Change::SetField { field, .. } = op.change()?
            && ["status", "type", FIELD].contains(&field.as_str())
        {
            written.insert(op.subject, op);
        }
    }
    let mut drafts = Vec::new();
    for (issue, cause) in written {
        let row: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT type, status FROM issues WHERE id = ?1 AND snooze IS NOT NULL",
                [issue.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((issue_type, status)) = row else {
            continue;
        };
        let scheme = schemes.of_in(tx, cause.project)?;
        let category = issue_type
            .zip(status)
            .and_then(|(issue_type, status)| scheme.category(&issue_type, &status));
        if category != Some(Category::Todo) {
            let subject = (cause.project, issue);
            drafts.push(crate::shortlist::cleared(cause, subject, FIELD));
        }
    }
    Ok(drafts)
}
