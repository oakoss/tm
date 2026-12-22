//! The ready queue: work an Agent can start now.

use std::collections::{BTreeMap, HashMap, HashSet};

use tm_core::filter::{Condition, Context, Literal, OPEN, Target, parse};
use tm_core::snooze::Snooze;
use tm_core::{ProjectId, Scheme};
use uuid::Uuid;

use crate::apply::uuid_from;
use crate::{GateView, Store, StoreError, query};

/// An Issue in the ready queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub issue: Uuid,
    /// Open Issues this one is the last open blocker of.
    pub unblocks: Vec<Uuid>,
    /// The id of the Link type through which it holds each of `unblocks`.
    pub via: BTreeMap<Uuid, String>,
}

/// The Issues that would be ready but for a snooze.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snoozed {
    pub total: usize,
    /// The first to come back at a time, and when.
    pub next: Option<(Uuid, i64)>,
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
        // One read, so what each unblocks is judged on the queue's own state.
        self.read(|store| {
            let ready = store.ready_ids_in(project)?;
            let blocks = store.blocks_between_open()?;
            let mut blockers: HashMap<Uuid, usize> = HashMap::new();
            for (_, dst) in blocks.keys() {
                *blockers.entry(*dst).or_default() += 1;
            }
            let mut held: HashMap<Uuid, Vec<(Uuid, String)>> = HashMap::new();
            for ((src, dst), link_type) in blocks {
                if blockers[&dst] == 1 {
                    held.entry(src).or_default().push((dst, link_type));
                }
            }
            Ok(ready
                .into_iter()
                .map(|issue| {
                    let mut unblocks = held.remove(&issue).unwrap_or_default();
                    unblocks.sort();
                    let via = unblocks.iter().cloned().collect();
                    let unblocks = unblocks.into_iter().map(|(dst, _)| dst).collect();
                    Ready {
                        issue,
                        unblocks,
                        via,
                    }
                })
                .collect())
        })
    }

    /// [`Store::ready_in`]'s Issues in its order, without what each unblocks,
    /// which takes reading every `blocks` Link between open Issues.
    ///
    /// # Errors
    ///
    /// As [`Store::ready`].
    pub fn ready_ids_in(&self, project: Option<ProjectId>) -> Result<Vec<Uuid>, StoreError> {
        let ready = self.queued(project, query::Queue::Ready)?;
        Ok(ready.into_iter().map(|(id, _)| id).collect())
    }

    /// What only its snooze keeps out of [`Store::ready_in`]'s queue.
    ///
    /// # Errors
    ///
    /// As [`Store::ready`].
    pub fn snoozed_in(&self, project: Option<ProjectId>) -> Result<Snoozed, StoreError> {
        let snoozed = self.queued(project, query::Queue::Snoozed)?;
        Ok(Snoozed {
            total: snoozed.len(),
            next: (snoozed.into_iter())
                .filter_map(|(id, until_ms)| Some((id, until_ms?)))
                .min_by_key(|(_, until_ms)| *until_ms),
        })
    }

    /// `queue`'s Issues in order, each with when a snooze until a time ends.
    fn queued(
        &self,
        project: Option<ProjectId>,
        queue: query::Queue,
    ) -> Result<Vec<(Uuid, Option<i64>)>, StoreError> {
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
            let holding = store.schemes.holding()?;
            let (sql, params) = query::ready(&todo, &open, holding, (queue, now_ms));
            let mut stmt = store.conn.prepare(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
            let mut ready = Vec::new();
            // Each Project's Scheme as Issues are labelled with it, looked up once.
            let mut schemes: HashMap<ProjectId, &Scheme> = HashMap::new();
            while let Some(row) = rows.next()? {
                let project = crate::apply::project_from(&row.get::<_, String>("project")?)?;
                let issue_type: Option<String> = row.get("type")?;
                let status: Option<String> = row.get("status")?;
                let scheme = if let Some(&scheme) = schemes.get(&project) {
                    scheme
                } else {
                    let scheme: &Scheme = store.schemes.of_in(&store.conn, project)?;
                    schemes.insert(project, scheme);
                    scheme
                };
                // Workflow transitions are no column, so these are judged as read.
                if !crate::membership::cannot_start_as(
                    scheme,
                    issue_type.as_deref(),
                    status.as_deref(),
                ) {
                    let snooze: Option<String> = row.get("snooze")?;
                    let until_ms = match snooze.as_deref().and_then(Snooze::parse) {
                        Some(Snooze::Until(until_ms)) => Some(until_ms),
                        Some(Snooze::Activity) | None => None,
                    };
                    ready.push((uuid_from(&row.get::<_, Vec<u8>>("id")?)?, until_ms));
                }
            }
            Ok(ready)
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
        for (src, dst) in self.read(Self::blocks_between_open)?.into_keys() {
            if wanted.contains(&dst) {
                blockers.entry(dst).or_default().push(src);
            }
        }
        for found in blockers.values_mut() {
            found.sort();
        }
        Ok(blockers)
    }

    /// The Gates holding each open Issue back now, as `is:blocked` counts them.
    ///
    /// # Errors
    ///
    /// [`StoreError::Clock`], or any SQLite failure.
    pub fn holding_gates(&self) -> Result<HashMap<Uuid, Vec<GateView>>, StoreError> {
        let open = self.schemes.resolve(&parse(OPEN)?, Context { me: None })?;
        crate::read::holding_gates(&self.conn, query::holding_gates(&open, self.utc_ms()?))
    }

    /// `(blocker, blocked)` for each `blocks` Link whose both ends are open.
    fn blocks_between_open(&self) -> Result<BTreeMap<(Uuid, Uuid), String>, StoreError> {
        let open = self.schemes.resolve(&parse(OPEN)?, Context { me: None })?;
        let holding = self.schemes.holding()?;
        let (sql, params) = query::open_blocks(&open, holding.clone());
        let mut stmt = self.conn.prepare(&sql)?;
        let mut blocks: BTreeMap<(Uuid, Uuid), String> = BTreeMap::new();
        let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            let pair = (
                uuid_from(&row.get::<_, Vec<u8>>(0)?)?,
                uuid_from(&row.get::<_, Vec<u8>>(1)?)?,
            );
            // A pair held by two Links counts once, named by the type that
            // holds longest, so what it says releases the target is true.
            let link_type: String = row.get(2)?;
            let rank = strictness(&holding, &link_type);
            if blocks
                .get(&pair)
                .is_none_or(|held| strictness(&holding, held) < rank)
            {
                blocks.insert(pair, link_type);
            }
        }
        Ok(blocks)
    }
}

/// How long a Link of `link_type` holds its target: a fallback's source
/// until cancelled, a subtree until all of it finishes, a blocker until done.
fn strictness(holding: &query::Holding, link_type: &str) -> u8 {
    let has = |types: &[String]| types.iter().any(|held| held == link_type);
    if has(&holding.failure) {
        2
    } else {
        u8::from(has(&holding.children))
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
        let (sql, params) = query::open_blocks(&open, store.schemes.holding().unwrap());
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
        let (sql, params) = query::compile(&resolved, store.schemes.holding().unwrap());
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

    /// Listing every open Issue to find each candidate's blockers took most
    /// of the ready query at 10,000 Issues; looking them up by the candidate
    /// did not.
    #[test]
    fn the_ready_query_looks_up_each_candidates_blockers() {
        let dir = std::env::temp_dir().join(format!("tm-store-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("store.db")).unwrap();
        let resolve = |filter: &str| {
            store
                .schemes
                .resolve(&parse(filter).unwrap(), Context { me: None })
                .unwrap()
        };
        let (sql, params) = query::ready(
            &resolve("category:todo"),
            &resolve(OPEN),
            store.schemes.holding().unwrap(),
            (query::Queue::Ready, 0),
        );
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
        let by_candidate = "SEARCH links USING COVERING INDEX links_by_dst (dst=? AND type=?)";
        assert!(plan.iter().any(|step| step == by_candidate), "{plan:#?}");
        let scans = plan.iter().filter(|step| step.starts_with("SCAN issues"));
        assert_eq!(scans.count(), 1, "{plan:#?}");
    }
}
