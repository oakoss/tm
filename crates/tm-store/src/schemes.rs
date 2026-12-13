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
    /// The Scheme of every Project not in `projects`.
    rest: Arc<Scheme>,
    projects: BTreeMap<ProjectId, Arc<Scheme>>,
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
        }
    }

    #[must_use]
    pub const fn new(
        here: Arc<Scheme>,
        rest: Arc<Scheme>,
        projects: BTreeMap<ProjectId, Arc<Scheme>>,
    ) -> Self {
        Self {
            here,
            rest,
            projects,
        }
    }

    #[must_use]
    pub const fn here(&self) -> &Arc<Scheme> {
        &self.here
    }

    #[must_use]
    pub fn of(&self, project: ProjectId) -> &Arc<Scheme> {
        self.projects.get(&project).unwrap_or(&self.rest)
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
            Some(project) => Ok(self.of(crate::apply::project_from(&project)?)),
            None => Ok(&self.rest),
        }
    }

    /// The Scheme of the Project holding `key`, current or retired; the
    /// Workspace's for a key no Project holds yet.
    pub(crate) fn of_key(&self, conn: &Connection, key: &str) -> Result<&Arc<Scheme>, StoreError> {
        Ok(
            match crate::project::key_holder(conn, &key.to_ascii_uppercase())? {
                Some(project) => self.of(project),
                None => &self.rest,
            },
        )
    }

    /// Checks `query`'s names against the directory's Scheme, and places
    /// each Issue in a category by its own Project's.
    pub(crate) fn resolve(
        &self,
        query: &Query,
        context: Context<'_>,
    ) -> Result<Resolved, FilterError> {
        let mut groups: Vec<(Vec<ProjectId>, &Arc<Scheme>)> = Vec::new();
        for (project, scheme) in &self.projects {
            if Arc::ptr_eq(scheme, &self.rest) || **scheme == *self.rest {
                continue;
            }
            match groups
                .iter_mut()
                .find(|(_, held)| Arc::ptr_eq(held, scheme))
            {
                Some((projects, _)) => projects.push(*project),
                None => groups.push((vec![*project], scheme)),
            }
        }
        let placing: Vec<Placing<'_>> = groups
            .iter()
            .map(|(projects, scheme)| Placing {
                projects: Some(projects),
                scheme,
            })
            .chain(std::iter::once(Placing {
                projects: None,
                scheme: &self.rest,
            }))
            .collect();
        resolve_placed(query, &self.here, &placing, context)
    }
}
