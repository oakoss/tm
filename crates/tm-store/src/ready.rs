//! The ready queue: work an Agent can start now.

use std::collections::{HashMap, HashSet};

use tm_core::ProjectId;
use tm_core::filter::{Condition, Context, Literal, OPEN, Target, parse};
use tm_core::link::BLOCKS;
use uuid::Uuid;

use crate::apply::uuid_from;
use crate::{Store, StoreError, query};

/// An Issue in the ready queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub issue: Uuid,
    /// Open Issues this one is the last open blocker of.
    pub unblocks: Vec<Uuid>,
}

impl Store {
    /// Unarchived Issues in the todo category that no unlapsed Claim holds,
    /// no open Issue blocks and whose Workflow lets them start, most urgent
    /// first and then oldest. An Issue is open until it is done, cancelled or
    /// archived. Parents and children do not affect readiness.
    ///
    /// # Errors
    ///
    /// [`StoreError::Clock`], any SQLite failure, or [`StoreError::Corrupt`]
    /// for a malformed row.
    pub fn ready(&self) -> Result<Vec<Ready>, StoreError> {
        self.ready_in(None)
    }

    /// [`Store::ready`], of `project`'s Issues alone when one is named. What
    /// each unblocks still spans Projects, as blocks do.
    ///
    /// # Errors
    ///
    /// As [`Store::ready`].
    pub fn ready_in(&self, project: Option<ProjectId>) -> Result<Vec<Ready>, StoreError> {
        let now_ms = self.utc_ms()?;
        self.read(|store| {
            let category = |filter: &str| {
                store
                    .schemes
                    .resolve(&parse(filter)?, Context { me: None })
                    .map_err(StoreError::from)
            };
            let mut todo = category("category:todo")?;
            if let Some(project) = project {
                todo.conditions.push(Condition::Match {
                    target: Target::Column("project"),
                    values: vec![Literal::Text(project.to_string())],
                    negated: false,
                });
            }
            let open = category(OPEN)?;

            let (sql, params) = query::ready(&todo, &open, BLOCKS, now_ms);
            let mut stmt = store.conn.prepare(&sql)?;
            let ready = stmt
                .query_map(rusqlite::params_from_iter(params), |row| {
                    row.get::<_, Vec<u8>>(0)
                })?
                .map(|id| uuid_from(&id?))
                .collect::<Result<Vec<_>, _>>()?;
            // Workflow transitions are no column, so these are judged as read.
            let stuck: HashSet<Uuid> = crate::read::issues(&store.conn, &store.schemes, &ready)?
                .iter()
                .filter(|view| {
                    crate::membership::cannot_start(store.schemes.of(view.project), view)
                })
                .map(|view| view.id)
                .collect();
            let ready: Vec<Uuid> = ready.into_iter().filter(|id| !stuck.contains(id)).collect();

            let blocks = store.blocks_between_open()?;
            let mut blockers: HashMap<Uuid, usize> = HashMap::new();
            for (_, dst) in &blocks {
                *blockers.entry(*dst).or_default() += 1;
            }
            let mut held: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
            for (src, dst) in blocks {
                if blockers[&dst] == 1 {
                    held.entry(src).or_default().push(dst);
                }
            }
            Ok(ready
                .into_iter()
                .map(|issue| {
                    let mut unblocks = held.remove(&issue).unwrap_or_default();
                    unblocks.sort();
                    Ready { issue, unblocks }
                })
                .collect())
        })
    }

    /// The open Issues blocking each of `issues`, for those an open Issue
    /// blocks, as `is:blocked` counts them.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn open_blockers(&self, issues: &[Uuid]) -> Result<HashMap<Uuid, Vec<Uuid>>, StoreError> {
        let wanted: HashSet<&Uuid> = issues.iter().collect();
        let mut blockers: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for (src, dst) in self.read(Self::blocks_between_open)? {
            if wanted.contains(&dst) {
                blockers.entry(dst).or_default().push(src);
            }
        }
        for found in blockers.values_mut() {
            found.sort();
        }
        Ok(blockers)
    }

    /// `(blocker, blocked)` for each `blocks` Link whose both ends are open.
    fn blocks_between_open(&self) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
        let open = self.schemes.resolve(&parse(OPEN)?, Context { me: None })?;
        let (sql, params) = query::open_blocks(&open, BLOCKS);
        let mut stmt = self.conn.prepare(&sql)?;
        let mut blocks = Vec::new();
        let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            blocks.push((
                uuid_from(&row.get::<_, Vec<u8>>(0)?)?,
                uuid_from(&row.get::<_, Vec<u8>>(1)?)?,
            ));
        }
        Ok(blocks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Probing every pair of open Issues took 10.9 s on 10,000 Issues and
    /// 3,000 Links; scanning the `blocks` Links took 17 ms.
    #[test]
    fn open_blocks_scans_the_links_instead_of_probing_pairs() {
        let dir = std::env::temp_dir().join(format!("tm-store-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("store.db")).unwrap();
        let open = store
            .schemes
            .resolve(&parse(OPEN).unwrap(), Context { me: None })
            .unwrap();
        let (sql, params) = query::open_blocks(&open, BLOCKS);
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(rusqlite::params_from_iter(params), |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            plan.iter()
                .any(|step| step == "SEARCH links USING PRIMARY KEY (type=?)"),
            "{plan:?}"
        );
    }

    #[test]
    fn is_blocked_scans_the_links_as_the_ready_queue_does() {
        let dir = std::env::temp_dir().join(format!("tm-store-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("store.db")).unwrap();
        let resolved = store
            .schemes
            .resolve(&parse("is:blocked").unwrap(), Context { me: None })
            .unwrap();
        let (sql, params) = query::compile(&resolved);
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(rusqlite::params_from_iter(params), |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            plan.iter()
                .any(|step| step == "SEARCH links USING PRIMARY KEY (type=?)"),
            "{plan:?}"
        );
    }
}
