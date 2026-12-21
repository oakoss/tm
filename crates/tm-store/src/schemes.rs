//! The Scheme each Project's Issues are checked and labelled with (ADR 0022):
//! a Project the repo maps has its own; every other Project has the
//! Workspace's.

use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension};
use tm_core::filter::{Context, FilterError, Placing, Query, Resolved, resolve_placed};
use tm_core::{ProjectId, Scheme};
use uuid::Uuid;

use crate::StoreError;

#[derive(Debug, Clone)]
pub struct Schemes {
    /// The Scheme of the Project the directory maps to, which a filter's
    /// names are checked against.
    here: Arc<Scheme>,
    /// The Scheme of every Project not in `projects` or `unheld`.
    rest: Arc<Scheme>,
    projects: BTreeMap<ProjectId, Arc<Scheme>>,
    /// By key, those of Projects the store did not hold when these were
    /// read, found by the key a Project holds when it is looked up.
    unheld: BTreeMap<String, Arc<Scheme>>,
}

impl Schemes {
    /// `scheme` for every Project.
    #[must_use]
    pub fn one(scheme: impl Into<Arc<Scheme>>) -> Self {
        let scheme = scheme.into();
        Self {
            here: Arc::clone(&scheme),
            rest: scheme,
            projects: BTreeMap::new(),
            unheld: BTreeMap::new(),
        }
    }

    /// `unheld` is keyed by Project key, for Projects not created yet.
    #[must_use]
    pub fn new(
        here: Arc<Scheme>,
        rest: Arc<Scheme>,
        projects: BTreeMap<ProjectId, Arc<Scheme>>,
        unheld: BTreeMap<String, Arc<Scheme>>,
    ) -> Self {
        let unheld = unheld
            .into_iter()
            .map(|(key, scheme)| (key.to_ascii_uppercase(), scheme))
            .collect();
        Self {
            here,
            rest,
            projects,
            unheld,
        }
    }

    #[must_use]
    pub const fn here(&self) -> &Arc<Scheme> {
        &self.here
    }

    /// The Scheme of `project` as these were read; a Project created or
    /// renamed since may have another, which [`Self::of_in`] finds.
    #[must_use]
    pub fn of(&self, project: ProjectId) -> &Arc<Scheme> {
        self.projects.get(&project).unwrap_or(&self.rest)
    }

    /// The keys whose Scheme waits for their Project to be created.
    pub fn unheld(&self) -> impl Iterator<Item = &str> {
        self.unheld.keys().map(String::as_str)
    }

    /// The Scheme of `project` by the keys it holds in `conn`, as the repo
    /// file's tables give it when read: its current key's, else the one
    /// read for it, else a retired key's.
    pub(crate) fn of_in(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<&Arc<Scheme>, StoreError> {
        if self.unheld.is_empty() {
            return Ok(self.of(project));
        }
        let keys: Vec<String> = conn
            .prepare_cached(
                "SELECT k.key FROM project_keys k JOIN projects p ON p.id = k.project
                 WHERE k.project = ?1 ORDER BY k.key = p.key DESC",
            )?
            .query_map([project.to_string()], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let (current, retired) = keys
            .split_first()
            .map_or((None, &[][..]), |(c, r)| (Some(c), r));
        if let Some(scheme) = current.and_then(|key| self.unheld.get(key)) {
            return Ok(scheme);
        }
        if let Some(scheme) = self.projects.get(&project) {
            return Ok(scheme);
        }
        Ok(retired
            .iter()
            .find_map(|key| self.unheld.get(key))
            .unwrap_or(&self.rest))
    }

    /// The Scheme of `issue`'s Project; the Workspace's, as for an unmapped
    /// Project, for an Issue the store does not hold.
    pub(crate) fn of_issue(
        &self,
        conn: &Connection,
        issue: Uuid,
    ) -> Result<&Arc<Scheme>, StoreError> {
        let project: Option<String> = conn
            .prepare_cached("SELECT project FROM issues WHERE id = ?1")?
            .query_row([issue.as_bytes()], |row| row.get(0))
            .optional()?;
        match project {
            Some(project) => self.of_in(conn, crate::apply::project_from(&project)?),
            None => Ok(&self.rest),
        }
    }

    /// The Scheme of the Project holding `key`, current or retired, or
    /// waiting for it; else the Workspace's.
    pub(crate) fn of_key(&self, conn: &Connection, key: &str) -> Result<&Arc<Scheme>, StoreError> {
        let key = key.to_ascii_uppercase();
        match crate::project::key_holder(conn, &key)? {
            Some(project) => self.of_in(conn, project),
            None => Ok(self.unheld.get(&key).unwrap_or(&self.rest)),
        }
    }

    /// The Link types that hold their target back. Link types are the
    /// Workspace's, so every Project's Scheme holds the same ones.
    pub(crate) fn holding(&self) -> Result<crate::query::Holding, StoreError> {
        let mut holding = crate::query::Holding::of(&self.rest);
        if !holding.failure.is_empty() {
            let unfailed = tm_core::filter::parse("-category:cancelled")?;
            holding.unfailed = self.resolve(&unfailed, Context { me: None })?.conditions;
        }
        Ok(holding)
    }

    /// Checks `query`'s names against the directory's Scheme, and places
    /// each Issue in a category by its own Project's.
    pub(crate) fn resolve(
        &self,
        query: &Query,
        context: Context<'_>,
    ) -> Result<Resolved, FilterError> {
        let mut groups: Vec<(Vec<ProjectId>, &Scheme)> = Vec::new();
        for (project, scheme) in &self.projects {
            if **scheme == *self.rest {
                continue;
            }
            match groups.iter_mut().find(|(_, held)| **held == **scheme) {
                Some((projects, _)) => projects.push(*project),
                None => groups.push((vec![*project], scheme)),
            }
        }
        let mapped: Vec<(&[ProjectId], &Scheme)> = groups
            .iter()
            .map(|(projects, scheme)| (projects.as_slice(), *scheme))
            .collect();
        let placing = Placing {
            mapped: &mapped,
            rest: &self.rest,
        };
        resolve_placed(query, &self.here, placing, context)
    }
}
