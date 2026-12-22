//! Ending a snooze when its Issue leaves todo, whatever moves it.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension as _, Transaction};
use tm_core::scheme::Category;
use tm_core::snooze::FIELD;
use tm_core::{Change, Op};
use uuid::Uuid;

use crate::{Draft, Provenance, Schemes, StoreError};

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
