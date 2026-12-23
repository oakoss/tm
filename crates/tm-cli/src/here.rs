//! The Workspace the working directory maps to, opened for a command.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tm_core::{Actor, ProjectId};
use tm_store::scheme_file::{self, AllSchemes, SchemeFileError};
use tm_store::workspace::{self, Found, Workspace, WorkspaceError};
use tm_store::{Claim, Schemes, Store, StoreError, Workplace, Written};
use uuid::Uuid;

use crate::backup;
use crate::error::CliError;
use crate::identity::{self, Identity, Var};
use crate::output::{Output, local_time};

/// How a command reads an environment variable, as [`identity::env`] does.
pub(crate) type Env = fn(&str) -> Option<Var>;

/// Where a command looks for its Workspace and its writer.
#[derive(Clone)]
pub(crate) struct Place {
    /// tm's home on this machine.
    pub(crate) home: PathBuf,
    pub(crate) cwd: PathBuf,
    pub(crate) env: Env,
}

impl Place {
    /// This process's: `TM_HOME` or the home directory, and its working
    /// directory and environment.
    pub(crate) fn process() -> Result<Self, CliError> {
        let cwd = std::env::current_dir()
            .map_err(|err| CliError::new("io", format!("working directory: {err}")))?;
        let home = workspace::home(std::env::var_os("TM_HOME"), std::env::home_dir())?;
        Ok(Self {
            home,
            cwd,
            env: identity::env,
        })
    }

    pub(crate) fn found(&self) -> Result<Found, CliError> {
        workspace::discover(&self.cwd)?.ok_or_else(|| {
            CliError::new(
                "no_workspace",
                "no .config/tm.toml maps this directory to a Workspace",
            )
            .fix("tm init")
        })
    }
}

pub(crate) struct Here {
    /// tm's home on this machine.
    pub(crate) home: PathBuf,
    /// The repo file that applies, and the directory holding it.
    pub(crate) found: Found,
    /// The working directory, resolved, for the path-to-Project mapping.
    pub(crate) cwd: PathBuf,
    pub(crate) store: Store,
    pub(crate) workspace: Workspace,
    /// Where the log ended when the store was opened.
    log_end: i64,
    /// The warning that this is the Snapshot, not the store, when it is.
    pub(crate) snapshot: Option<String>,
    /// What every command reports, such as operations that did not apply.
    pub(crate) warnings: Vec<String>,
    /// Private, as the store recorded its harness sessions from it at open.
    env: Env,
    passed: Vec<Claim>,
}

/// A Here, with the Scheme file that could not be read when there is one; its
/// store then holds the built-in Scheme, and only `tm doctor` goes on.
pub(crate) type PastScheme = (Here, Option<SchemeFileError>);

impl Here {
    /// The environment this Here reads its writer and reader from.
    pub(crate) fn env(&self) -> Env {
        self.env
    }

    /// When this command committed a write, publishes the Snapshot and takes
    /// the day's backup; the warnings of what failed.
    pub(crate) fn after_write(&self) -> Vec<String> {
        match self.store.log_end() {
            Ok(end) if end == self.log_end => Vec::new(),
            _ => publish(&self.store, &self.workspace)
                .into_iter()
                .chain(backup::daily(self, jiff::ZonedDateTime::now().date()))
                .collect(),
        }
    }
}

/// Publishes `workspace`'s Snapshot from `store`. A failure is a warning, not
/// an error: the write stands, and the next one publishes again.
pub(crate) fn publish(store: &Store, workspace: &Workspace) -> Option<String> {
    store
        .publish_snapshot(&workspace.snapshot_path())
        .err()
        .map(|err| not_published(&err))
}

pub(crate) fn not_published(cause: &dyn std::fmt::Display) -> String {
    format!("the read-only Snapshot was not updated: {cause}")
}

/// Opens the store the repo file at or above the working directory names.
///
/// # Errors
///
/// `no_workspace` with the fix `tm init` when no repo file maps the
/// directory, or the Workspace and store errors opening it.
pub(crate) fn open() -> Result<Here, CliError> {
    open_at(&Place::process()?)
}

/// [`open`] at `place`.
pub(crate) fn open_at(place: &Place) -> Result<Here, CliError> {
    open_warning(place, unapplied_warning)
}

/// [`open`] for `tm rebuild`, which makes the table of operations that did
/// not apply again, so a missing one is not read first.
pub(crate) fn open_to_rebuild() -> Result<Here, CliError> {
    open_warning(&Place::process()?, |_| Ok(Vec::new()))
}

/// What every command warns of: logged operations that did not apply.
fn unapplied_warning(store: &Store) -> Result<Vec<String>, CliError> {
    Ok(unapplied(store)?.into_iter().collect())
}

fn open_warning(
    place: &Place,
    warnings: fn(&Store) -> Result<Vec<String>, CliError>,
) -> Result<Here, CliError> {
    let found = place.found()?;
    match workspace::workspace_for(&place.home, &found) {
        Ok((workspace, store)) => opened(place, found, workspace, store, warnings)
            .map(noticed)
            .and_then(schemed),
        Err(err) => Err(match refused(&err) {
            Some(path) => CliError::new(
                "read_only",
                format!(
                    "{}: this process may not open the store for writing, as in a sandbox; run it where it may",
                    path.display()
                ),
            ),
            None => err.into(),
        }),
    }
}

/// [`open`] for a command that only reads. Where this process may not open
/// the store, as in a sandbox that denies every write, it reads the Snapshot
/// the last write published, with a warning saying when.
///
/// # Errors
///
/// As [`open`], or `read_only` when no Snapshot has been published.
pub(crate) fn read() -> Result<Here, CliError> {
    read_at(&Place::process()?)
}

/// [`read`] at `place`.
pub(crate) fn read_at(place: &Place) -> Result<Here, CliError> {
    read_past_scheme_at(place).and_then(schemed)
}

/// [`read`] for `tm doctor`, which reports a Scheme file that cannot be read
/// rather than stopping at it.
pub(crate) fn read_past_scheme() -> Result<PastScheme, CliError> {
    read_past_scheme_at(&Place::process()?)
}

pub(crate) fn read_past_scheme_at(place: &Place) -> Result<PastScheme, CliError> {
    let found = place.found()?;
    let store_path = match workspace::workspace_for(&place.home, &found) {
        Ok((workspace, store)) => {
            return opened(place, found, workspace, store, unapplied_warning).map(noticed);
        }
        Err(err) => match refused(&err) {
            Some(path) => path.to_path_buf(),
            None => return Err(err.into()),
        },
    };
    let workspace = workspace::locate(&place.home, &found)?;
    let path = workspace.snapshot_path();
    let Ok(published) = fs::metadata(&path).and_then(|metadata| metadata.modified()) else {
        return Err(CliError::new(
            "read_only",
            format!(
                "{}: this process may not open the store, as in a sandbox, and no Snapshot has been published to read instead; any write where tm may write the store publishes one",
                store_path.display()
            ),
        ));
    };
    let store = Store::open_snapshot(&path, workspace.id)?;
    let (mut here, fault) = opened(place, found, workspace, store, unapplied_warning)?;
    let published = snapshot_read(published);
    here.warnings.insert(0, published.clone());
    here.snapshot = Some(published);
    Ok((here, fault))
}

/// `opened`, with the notice of a Scheme changed since this directory last
/// read it. A Snapshot is not given one, as its reader cannot record it.
fn noticed((mut here, fault): PastScheme) -> PastScheme {
    if fault.is_none()
        && let Some(notice) = crate::scheme_seen::notice(&here)
    {
        here.warnings.push(notice);
    }
    (here, fault)
}

/// The warning that what is shown was read from a Snapshot published at
/// `published`.
pub(crate) fn snapshot_read(published: SystemTime) -> String {
    let published_ms = published
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| i64::try_from(age.as_millis()).unwrap_or(i64::MAX));
    format!(
        "read from the Snapshot published {}",
        local_time(published_ms)
    )
}

/// The warning every command gives while logged operations have not applied
/// in full, a lost Claim apart.
///
/// # Errors
///
/// Reading the store.
pub(crate) fn unapplied(store: &Store) -> Result<Option<String>, StoreError> {
    let unapplied = store
        .unapplied()?
        .iter()
        .filter(|row| !row.is_lost_claim())
        .count();
    Ok((unapplied > 0).then(|| {
        format!(
            "{unapplied} logged operation{} did not apply in full; tm doctor will list {}",
            if unapplied == 1 { "" } else { "s" },
            if unapplied == 1 { "it" } else { "them" }
        )
    }))
}

/// The store this process was refused, when that is why opening failed.
fn refused(err: &WorkspaceError) -> Option<&Path> {
    match err {
        WorkspaceError::OpenStore { path, source } if source.is_refused() => Some(path),
        _ => None,
    }
}

fn opened(
    place: &Place,
    found: Found,
    workspace: Workspace,
    store: Store,
    warnings: fn(&Store) -> Result<Vec<String>, CliError>,
) -> Result<PastScheme, CliError> {
    let cwd = canonical(&place.cwd)?;
    let log_end = store.log_end()?;
    let mut warnings = warnings(&store)?;
    let store = store.working_in(Workplace {
        dir: Some(found.dir.display().to_string()),
        harnesses: identity::harness_sessions(place.env),
    });
    let (store, fault) = match schemes_at(&found, &workspace, &cwd) {
        Ok(all) => {
            let schemes = by_project(&store, all)?;
            warnings.extend(unheld_warnings(&schemes));
            (store.with_schemes(schemes), None)
        }
        Err(fault) => (store, Some(fault)),
    };
    let here = Here {
        home: place.home.clone(),
        found,
        cwd,
        store,
        workspace,
        log_end,
        snapshot: None,
        warnings,
        env: place.env,
        passed: Vec::new(),
    };
    Ok((here, fault))
}

/// Every Scheme `workspace` and `found`'s repo resolve to, with the key of
/// the Project `found` maps `cwd` to (ADR 0022). `cwd` is canonical, as
/// [`canonical`] returns.
///
/// # Errors
///
/// [`SchemeFileError`] when a Scheme file cannot be used.
pub(crate) fn schemes_at(
    found: &Found,
    workspace: &Workspace,
    cwd: &Path,
) -> Result<(AllSchemes, String), SchemeFileError> {
    let (mapped, project) = mapping(found, cwd);
    let all = scheme_file::read_all(&workspace.dir, Some(&found.dir), &mapped)?;
    Ok((all, project))
}

/// Every Project key `found`'s repo file maps, and the one it maps `cwd` to.
pub(crate) fn mapping<'a>(found: &'a Found, cwd: &Path) -> (Vec<&'a str>, String) {
    let relative = cwd.strip_prefix(&found.dir).unwrap_or(cwd);
    let project = found.file.project_for(relative);
    let mapped = std::iter::once(found.file.project.as_str())
        .chain(found.file.paths.iter().map(|path| path.project.as_str()))
        .collect();
    (mapped, project.to_owned())
}

/// The directory's Scheme alone, with the layer each field comes from.
///
/// # Errors
///
/// As [`schemes_at`].
pub(crate) fn layered_at(
    found: &Found,
    workspace: &Workspace,
    cwd: &Path,
) -> Result<scheme_file::Layered, SchemeFileError> {
    schemes_at(found, workspace, cwd).map(|(all, project)| all.of(&project))
}

/// `all` by Project id, `here`'s as the directory's; a key no Project holds
/// yet waits for its Project by key. A Project whose current and retired
/// keys both have tables takes its current key's.
pub(crate) fn by_project(
    store: &Store,
    (all, here): (AllSchemes, String),
) -> Result<Schemes, StoreError> {
    let rest = Arc::new(all.workspace.scheme);
    let mut mine = Arc::clone(&rest);
    let (mut projects, mut unheld) = (BTreeMap::new(), BTreeMap::new());
    for (key, layered) in all.projects {
        let scheme = Arc::new(layered.scheme);
        if key.eq_ignore_ascii_case(&here) {
            mine = Arc::clone(&scheme);
        }
        let Some(project) = store.project_by_key(&key)? else {
            unheld.insert(key, scheme);
            continue;
        };
        let current = store
            .project_key(project)?
            .is_some_and(|held| held.eq_ignore_ascii_case(&key));
        if current || !projects.contains_key(&project) {
            projects.insert(project, scheme);
        }
    }
    Ok(Schemes::new(mine, rest, projects, unheld))
}

pub(crate) fn unheld_warning(key: &str) -> String {
    format!(
        "{} has Scheme tables for Project {key}, which this Workspace does not have; they apply once it does",
        scheme_file::REPO_FILE
    )
}

fn unheld_warnings(schemes: &Schemes) -> impl Iterator<Item = String> + '_ {
    schemes.unheld().map(unheld_warning)
}

/// Takes out of `warnings` [`unheld_warning`]s for the Projects a write
/// gave `store` since it opened.
pub(crate) fn drop_held(store: &Store, warnings: &mut Vec<String>) {
    let held: Vec<String> = store
        .schemes()
        .unheld()
        .filter(|key| matches!(store.project_by_key(key), Ok(Some(_))))
        .map(unheld_warning)
        .collect();
    warnings.retain(|warning| !held.contains(warning));
}

/// The error of a live Scheme file that cannot be used, with the command that
/// judges its repair.
pub(crate) fn unusable(fault: SchemeFileError) -> CliError {
    CliError::from(fault).fix("tm scheme check '<file>'")
}

/// The Here, unless its Scheme file could not be read (ADR 0022).
fn schemed((here, fault): PastScheme) -> Result<Here, CliError> {
    match fault {
        Some(fault) => Err(unusable(fault)),
        None => Ok(here),
    }
}

/// The path writes to Issues and Claims take: the store's warnings come
/// before the identity warnings `write` returns, on success and failure; on
/// success the output's own follow, and those of a failed publish or backup
/// last.
pub(crate) fn write(
    write: impl FnOnce(&mut Here) -> Result<(Output, Vec<String>), CliError>,
) -> Result<Output, CliError> {
    write_at(&Place::process()?, write)
}

/// [`write`] at `place`.
pub(crate) fn write_at(
    place: &Place,
    write: impl FnOnce(&mut Here) -> Result<(Output, Vec<String>), CliError>,
) -> Result<Output, CliError> {
    let (output, warnings, published) = write_with_at(place, write)?;
    Ok(merged(output, warnings, published))
}

/// [`write`] at `place` for the TUI, whose screens read the store's warnings
/// afresh after each write: the write carries only its own.
pub(crate) fn write_shown_at(
    place: &Place,
    write: impl FnOnce(&mut Here) -> Result<(Output, Vec<String>), CliError>,
) -> Result<Output, CliError> {
    let Wrote {
        result,
        own,
        published,
        ..
    } = wrote_at(place, write)?;
    match result {
        Ok(output) => Ok(merged(output, own, published)),
        Err(err) => Err(err.warned(own).warned(published)),
    }
}

/// `warnings`, then the output's own, then `published`, each once.
fn merged(mut output: Output, mut warnings: Vec<String>, published: Vec<String>) -> Output {
    warnings.append(&mut output.warnings);
    warnings.extend(published);
    // A command may warn of a Claim the store also reports passing.
    let mut seen = HashSet::new();
    warnings.retain(|warning| seen.insert(warning.clone()));
    output.warnings = warnings;
    output
}

/// As [`write`], for a caller that places its own warnings: the store's and
/// the identity's, then those of a failed publish or backup, apart.
pub(crate) fn write_with<T>(
    write: impl FnOnce(&mut Here) -> Result<(T, Vec<String>), CliError>,
) -> Result<(T, Vec<String>, Vec<String>), CliError> {
    write_with_at(&Place::process()?, write)
}

fn write_with_at<T>(
    place: &Place,
    write: impl FnOnce(&mut Here) -> Result<(T, Vec<String>), CliError>,
) -> Result<(T, Vec<String>, Vec<String>), CliError> {
    let Wrote {
        result,
        mut store,
        own,
        published,
    } = wrote_at(place, write)?;
    store.extend(own);
    match result {
        Ok(value) => Ok((value, store, published)),
        Err(err) => {
            store.extend(published);
            Err(err.warned(store))
        }
    }
}

/// A write's result with its warnings apart: the store's as it was opened,
/// the write's own, and those of a failed publish or backup.
struct Wrote<T> {
    result: Result<T, CliError>,
    store: Vec<String>,
    own: Vec<String>,
    published: Vec<String>,
}

fn wrote_at<T>(
    place: &Place,
    write: impl FnOnce(&mut Here) -> Result<(T, Vec<String>), CliError>,
) -> Result<Wrote<T>, CliError> {
    let mut here = open_at(place)?;
    let store = std::mem::take(&mut here.warnings);
    let written = write(&mut here);
    let mut own = Vec::new();
    if written.is_ok() {
        own.extend(here.record_name());
    }
    own.extend(here.passed());
    let published = here.after_write();
    let result = written.map(|(value, identity_warnings)| {
        own.extend(identity_warnings);
        value
    });
    Ok(Wrote {
        result,
        store,
        own,
        published,
    })
}

/// tm's home, the working directory and its repo file, with the store unopened.
///
/// # Errors
///
/// As [`open`], before the store is opened.
pub(crate) fn find() -> Result<(PathBuf, PathBuf, Found), CliError> {
    let place = Place::process()?;
    let found = place.found()?;
    Ok((place.home, place.cwd, found))
}

/// The Project, and its key, that the repo file maps `cwd` to.
///
/// # Errors
///
/// `not_found` when the Workspace has no Project with the mapped key.
pub(crate) fn mapped_project<'a>(
    store: &Store,
    found: &'a Found,
    cwd: &Path,
) -> Result<(ProjectId, &'a str), CliError> {
    let relative = cwd.strip_prefix(&found.dir).unwrap_or(cwd);
    let key = found.file.project_for(relative);
    let project = store.project_by_key(key)?.ok_or_else(|| {
        CliError::new(
            "not_found",
            format!(
                "{} maps this directory to Project {key}, which this Workspace does not have",
                found.path.display()
            ),
        )
        .with("kind", "project")
        .with("reference", key)
    })?;
    Ok((project, key))
}

/// The working directory as the repo file's directory is written, so one
/// strips the other.
pub(crate) fn canonical(cwd: &Path) -> Result<PathBuf, CliError> {
    std::fs::canonicalize(cwd).map_err(|err| {
        CliError::new("io", format!("working directory: {err}"))
            .with("path", cwd.display().to_string())
    })
}

impl Here {
    /// A write that changed nothing gets no undo hint, since following it
    /// fails. `writer` is warned of each Issue it wrote whose Claim another
    /// Agent took over from it, as no write is protected yet (ADR 0009).
    pub(crate) fn undoable(
        &self,
        mut output: Output,
        batch: Uuid,
        writer: &Actor,
    ) -> Result<Output, CliError> {
        // The write has landed, so a failed check only warns.
        match self.takeovers(writer, Some(batch)) {
            Ok(warnings) => output
                .warnings
                .extend(warnings.into_iter().map(|(_, warning)| warning)),
            Err(err) => output.warnings.push(format!(
                "the write landed, but whether another Agent took over your Claims is unknown: {}",
                err.message
            )),
        }
        Ok(output.batched(batch, self.store.can_undo(batch)?))
    }

    /// Keeps the Claims `written` went past for [`Here::passed`].
    pub(crate) fn passing<T>(&mut self, written: Written<T>) -> T {
        written.into_inner(&mut self.passed)
    }

    /// A warning for each Issue whose protected field a human's or a forced
    /// write set while another session's Claim held it. The write has
    /// landed, so a Key that cannot be read falls back to the id.
    fn passed(&mut self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut warnings = Vec::new();
        for held in std::mem::take(&mut self.passed) {
            if !seen.insert(held.issue) {
                continue;
            }
            match self.store.issue(held.issue) {
                Ok(view) => warnings.push(crate::claim::held_warning(
                    view.and_then(|view| view.key).as_deref(),
                    &held,
                )),
                Err(err) => warnings.push(format!(
                    "{}; its Key could not be read: {err}",
                    crate::claim::held_warning(None, &held)
                )),
            }
        }
        warnings
    }

    /// A warning for each Claim another Agent took over from `writer`, among
    /// the Issues `batch` wrote, or all of them, with the id of the Claim
    /// that took it over.
    pub(crate) fn takeovers(
        &self,
        writer: &Actor,
        batch: Option<Uuid>,
    ) -> Result<Vec<(Uuid, String)>, CliError> {
        let mut warnings = Vec::new();
        for held in self.store.taken_over_from(writer, batch)? {
            let key = self.store.issue(held.issue)?.and_then(|view| view.key);
            let warning = format!(
                "{} is now held by {} for {}; your Claim lapsed",
                tm_store::shown_key(key.as_deref(), held.issue),
                held.taker(),
                held.on_behalf_of
            );
            warnings.push((held.id, warning));
        }
        Ok(warnings)
    }

    /// As [`mapped_project`], for the working directory.
    pub(crate) fn project(&self) -> Result<ProjectId, CliError> {
        mapped_project(&self.store, &self.found, &self.cwd).map(|(project, _)| project)
    }

    /// Every Project the repo file maps, by its key and its paths', with its
    /// current key, which a retired key the file still names resolves to:
    /// those whose Scheme files this repo reads. A key the Workspace lacks
    /// is left out.
    pub(crate) fn repo_projects(&self) -> Result<Vec<(ProjectId, String)>, StoreError> {
        let file = &self.found.file;
        let keys =
            std::iter::once(&file.project).chain(file.paths.iter().map(|path| &path.project));
        let mut projects: Vec<(ProjectId, String)> = Vec::new();
        for key in keys {
            if let Some(id) = self.store.project_by_key(key)?
                && !projects.iter().any(|(held, _)| *held == id)
            {
                let current = self.store.project_key(id)?.unwrap_or_else(|| key.clone());
                projects.push((id, current));
            }
        }
        Ok(projects)
    }

    /// Records git's `user.name` as the name of the person writing as git's
    /// `user.email` (ADR 0019), once their command has written: a dry run or
    /// a refusal leaves the log as it was. Under `TM_ACTOR` or as an Agent
    /// git's name is not the writer's; a warning when recording fails.
    fn record_name(&mut self) -> Option<String> {
        let env = self.env;
        if env("TM_ACTOR").is_some() || identity::agent_detected(env) {
            return None;
        }
        if self.store.appended() == 0 {
            return None;
        }
        let email = identity::git_email(&self.found.dir).ok()?;
        let name = match identity::git_name(&self.found.dir) {
            Ok(name) => name?,
            Err(why) => return Some(format!("cannot record your name: {why}")),
        };
        let project = self.project().ok()?;
        let recorded = self
            .store
            .record_name(&Actor::human(&email), project, &name);
        recorded
            .err()
            .map(|err| format!("cannot record your name {name:?} from git's user.name: {err}"))
    }

    /// Who writes from here. A command that goes on without one asks
    /// [`identity::writer_in`] instead.
    ///
    /// # Errors
    ///
    /// `no_identity` when tm cannot tell.
    pub(crate) fn writer(&self) -> Result<Identity, CliError> {
        identity::required_in(self.env, &self.found.dir)
    }

    /// Who reads from here, as [`identity::reader`] tells writers apart.
    ///
    /// # Errors
    ///
    /// Why tm cannot tell, for the caller to word.
    pub(crate) fn reader(&self) -> Result<Identity, String> {
        identity::reader_in(self.env, &self.found.dir)
    }

    /// The Issue a Key, matched without case and through retired Project
    /// keys, a full UUID, or an Issue's id at an import's source names, in
    /// that order. A UUID prefix is never guessed at.
    ///
    /// # Errors
    ///
    /// `not_found` when nothing has that Key or id, naming `tm show` when it
    /// is an imported comment's id, or `invalid_value` when the text is no
    /// Key and no imported id, or an imported id more than one Issue holds.
    pub(crate) fn issue(&self, reference: &str) -> Result<Uuid, CliError> {
        let (issue, refused) = self.lookup(reference)?;
        if let Some(issue) = issue {
            return Ok(issue);
        }
        if !self.store.comments_by_import_id(reference)?.is_empty() {
            return Err(CliError::new(
                "not_found",
                format!("{reference} is a comment; tm show {reference} shows its Issue"),
            )
            .with("kind", "issue")
            .with("reference", reference));
        }
        Err(refused)
    }

    /// The Issue a reference names, as [`Here::issue`] reads it, or an
    /// imported comment's id, such as Trekker's `CMT-243`, names with the
    /// comment; for where the comment is what was asked for.
    ///
    /// # Errors
    ///
    /// As [`Here::issue`], or `invalid_value` for an imported comment id more
    /// than one comment holds.
    pub(crate) fn find(&self, reference: &str) -> Result<(Uuid, Option<Uuid>), CliError> {
        let (issue, refused) = self.lookup(reference)?;
        if let Some(issue) = issue {
            return Ok((issue, None));
        }
        match self.store.comments_by_import_id(reference)?.as_slice() {
            [] => Err(refused),
            [(issue, comment)] => Ok((*issue, Some(*comment))),
            several => Err(imported_twice(reference, several.iter().map(|(_, c)| *c))),
        }
    }

    /// The Issue a full UUID, a Key or an imported Issue id names, else the
    /// error to give when nothing else does either.
    fn lookup(&self, reference: &str) -> Result<(Option<Uuid>, CliError), CliError> {
        let not_found = || {
            CliError::new("not_found", format!("no Issue is {reference}"))
                .with("kind", "issue")
                .with("reference", reference)
        };
        let mut refused = not_found();
        if let Ok(id) = Uuid::parse_str(reference) {
            if self.store.issue(id)?.is_some() {
                return Ok((Some(id), refused));
            }
        } else {
            match self.store.issue_by_key(reference) {
                Ok(Some(issue)) => return Ok((Some(issue), refused)),
                Ok(None) => {}
                Err(err @ StoreError::Invalid { .. }) => refused = err.into(),
                Err(err) => return Err(err.into()),
            }
        }
        match self.store.issues_by_import_id(reference)?.as_slice() {
            [] => Ok((None, refused)),
            [only] => Ok((Some(*only), refused)),
            several => Err(imported_twice(reference, several.iter().copied())),
        }
    }
}

fn imported_twice(reference: &str, ids: impl Iterator<Item = Uuid>) -> CliError {
    CliError::new(
        "invalid_value",
        format!("{reference} is imported more than once; name it by its Key"),
    )
    .with("field", "issue")
    .with("matches", ids.map(|id| id.to_string()).collect::<Vec<_>>())
}

/// A repo mapped to a new Workspace with Project `TM`, under a home of its
/// own, for tests that run a command's core in this process.
#[cfg(test)]
pub(crate) fn fixture() -> Place {
    // As `TM_ACTOR=jace` with no harness, so git and this process's own
    // environment are never read.
    fixture_as(|name| (name == "TM_ACTOR").then(|| Ok("jace".to_owned())))
}

/// [`fixture`] reading `env`.
#[cfg(test)]
pub(crate) fn fixture_as(env: Env) -> Place {
    let root = std::env::temp_dir().join(format!("tm-here-{}", Uuid::now_v7()));
    let (home, repo) = (root.join("home"), root.join("repo"));
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join(".config")).unwrap();
    let id = Uuid::now_v7();
    let (_, mut store) = Workspace::create(&home, id).unwrap();
    store
        .create_project(&Actor::human("jace"), "TM", "Core")
        .unwrap();
    let file = format!("workspace = \"{id}\"\nproject = \"TM\"\n");
    fs::write(repo.join(".config/tm.toml"), file).unwrap();
    Place {
        home,
        cwd: repo,
        env,
    }
}

/// Writes `text` as the Scheme file of the Workspace `place` maps to.
#[cfg(test)]
pub(crate) fn fixture_scheme(place: &Place, text: &str) {
    let file = fs::read_to_string(place.cwd.join(".config/tm.toml")).unwrap();
    let id = workspace::RepoFile::parse(&file).unwrap().workspace;
    fs::write(Workspace::at(&place.home, id).dir.join("scheme.toml"), text).unwrap();
}

/// A Scheme whose chore Workflow runs todo, doing (active), review (active)
/// and done, each of the first three requiring what `requires` gives it;
/// `area` is a number and `tags` a `multi_select`.
#[cfg(test)]
pub(crate) fn gated_scheme(requires: [&str; 3]) -> String {
    let [todo, doing, review] = requires.map(|fields| format!("[{fields}]"));
    format!(
        "[fields.area]\ntype = \"number\"\n\n[fields.tags]\ntype = \"multi_select\"\noptions = [{{ id = \"x\" }}, {{ id = \"y\" }}]\n\n[workflows.gated]\nstart = \"todo\"\nstatuses = [\n  {{ id = \"todo\", category = \"todo\", requires = {todo} }},\n  {{ id = \"doing\", category = \"active\", requires = {doing} }},\n  {{ id = \"review\", category = \"active\", requires = {review} }},\n  {{ id = \"done\", category = \"done\" }},\n]\n\n[types.chore]\nworkflow = \"gated\"\n"
    )
}

/// The Issue `key` at `place`, read afresh.
#[cfg(test)]
pub(crate) fn fixture_issue(place: &Place, key: &str) -> tm_store::IssueView {
    let here = open_at(place).unwrap();
    let id = here.store.issue_by_key(key).unwrap().unwrap();
    here.store.issue(id).unwrap().unwrap()
}

/// An asker answering each field a `missing_fields` refusal names from
/// `answers`; past five refusals it stops, so a loop that never takes its
/// answers ends.
#[cfg(test)]
pub(crate) fn answering<'a>(
    answers: &'a [(&'a str, &'a str)],
) -> impl FnMut(&CliError) -> Result<Option<crate::prompt::Answers>, CliError> + 'a {
    let mut asked = 0;
    move |err: &CliError| {
        asked += 1;
        if asked > 5 || err.code != "missing_fields" {
            return Ok(None);
        }
        let named = err.details["fields"].as_array().unwrap();
        Ok(Some(
            named
                .iter()
                .map(|field| {
                    let name = field["name"].as_str().unwrap();
                    let (_, value) = answers.iter().find(|(asked, _)| *asked == name).unwrap();
                    (name.to_owned(), (*value).to_owned())
                })
                .collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Claude Code's session `sess-1`, writing for jace.
    fn claude(name: &str) -> Option<Var> {
        match name {
            "TM_ACTOR" => Some(Ok("jace".to_owned())),
            "CLAUDE_CODE_SESSION_ID" => Some(Ok("sess-1".to_owned())),
            _ => None,
        }
    }

    #[test]
    fn a_here_reads_its_writer_reader_and_session_from_the_place_it_opened_at() {
        let mut here = open_at(&fixture_as(claude)).unwrap();
        let writer = here.writer().unwrap().actor;
        let reader = here.reader().unwrap().actor;
        for actor in [&writer, &reader] {
            assert_eq!(
                (actor.name(), actor.is_agent(), actor.session()),
                ("claude", true, Some("sess-1")),
                "{actor:?}"
            );
        }
        let project = here.project().unwrap();
        here.store
            .create_issue(&writer, project, "task", "alpha")
            .unwrap();
        let place = here.store.session_place("sess-1").unwrap().unwrap();
        assert_eq!(place.harness.as_deref(), Some("claude"), "{place:?}");
    }
}
