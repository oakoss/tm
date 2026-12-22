//! Snoozing an Issue, and ending its snooze when it leaves todo, whatever
//! moves it.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension as _, Transaction};
use tm_core::scheme::Category;
use tm_core::snooze::{FIELD, Snooze};
use tm_core::{Actor, Change, Op};
use uuid::Uuid;

use crate::{Draft, Provenance, Schemes, Store, StoreError, Written, read};

impl Store {
    /// Snoozes `issue`, replacing any snooze it has, or with `None` ends the
    /// one it has; nothing is written when there is none to end.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] for a snooze of a started, finished or
    /// archived Issue, or as [`Store::append_all`].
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
    let state = if view.archived() {
        "archived"
    } else if view.waits_to_start() {
        return Ok(());
    } else {
        let status = view.fields.get("status").and_then(|status| status.as_str());
        status.unwrap_or_default()
    };
    Err(StoreError::Invalid {
        field: FIELD.into(),
        reason: format!("holds back work not yet started, and the Issue is {state}"),
        valid: Vec::new(),
    })
}

/// The writes that clear the snooze of each Issue `ops` took out of todo.
/// One in Triage keeps a snooze the batch gave it, or one no Status write
/// touched.
pub(crate) fn clearing(
    tx: &Transaction<'_>,
    schemes: &Schemes,
    ops: &[Op],
) -> Result<Vec<(Draft, Option<Provenance>)>, StoreError> {
    let mut written: BTreeMap<Uuid, &Op> = BTreeMap::new();
    let (mut moved, mut set) = (BTreeSet::new(), BTreeSet::new());
    for op in ops {
        let Change::SetField { field, value, .. } = op.change()? else {
            continue;
        };
        match field.as_str() {
            "status" => {
                moved.insert(op.subject);
            }
            FIELD if !value.is_null() => {
                set.insert(op.subject);
            }
            "type" => {}
            _ => continue,
        }
        written.insert(op.subject, op);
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
            .and_then(|(issue_type, status)| scheme.category(&issue_type, &status))
            .unwrap_or(Category::Triage);
        let keeps = match category {
            Category::Todo => true,
            Category::Triage => set.contains(&issue) || !moved.contains(&issue),
            Category::Active | Category::Done | Category::Cancelled => false,
        };
        if !keeps {
            let subject = (cause.project, issue);
            drafts.push(crate::shortlist::cleared(cause, subject, FIELD));
        }
    }
    Ok(drafts)
}
