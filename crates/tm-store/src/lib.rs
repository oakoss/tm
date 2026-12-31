//! SQLite store: the operation log, its table projections and the read-only Snapshot.
//!
//! The log is the source of truth (ADR 0005). Every write appends one operation
//! and applies it to the projection tables in the same `BEGIN IMMEDIATE`
//! transaction; `rebuild` regenerates the projections from the log.

mod apply;
mod ask;
mod beads;
mod claim;
mod creation;
mod damage;
mod export;
mod family;
mod finding;
mod history;
mod import;
mod import_exported_findings;
mod import_findings;
mod import_list;
mod import_memory;
mod import_record;
mod log;
mod membership;
mod memory;
mod mentions;
mod next;
mod notifications;
mod people;
mod project;
mod query;
mod read;
mod ready;
mod record;
mod schema;
pub mod scheme_file;
mod schemes;
mod session;
mod shortlist;
mod snapshot;
mod snooze;
mod trekker;
mod undo;
mod validate;
mod version;
pub mod view;
mod watch;
pub mod workspace;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{
    Connection, ErrorCode, MAIN_DB, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
    params,
};
use tm_core::filter::{
    Context, FilterError, IssueField, Query, Term, Value as FilterValue, parse, same_field,
    takes_issue, takes_reference,
};
use tm_core::hlc::MAX_MS;
use tm_core::op::CURRENT_VERSION;
use tm_core::violation::{self, Violation};
use tm_core::{Actor, Change, Hlc, Op, OpError, ProjectId, Scheme};
use uuid::Uuid;

use apply::{apply, rust_int, sql_int, uuid_from};

pub use beads::{BeadsExport, BeadsImported, read_beads};
pub use claim::{
    AgentClaims, Claim, ClaimState, Holder, PROTECTED_FIELDS, TakenWith, short_session,
};
pub use creation::{Created, NewIssue};
pub use damage::{Damaged, Inspection, inspect};
pub use export::{Exported, Restored, copy_store, read_export, read_export_ids};
pub use family::{Lineage, ParentOutcome, ParentStart};
pub use finding::{Added, FindingView};
pub use history::HistoryEntry;
pub use import::{Conflict, RecordOutcome, RecordsImported};
pub use import_exported_findings::ExportedFindingOutcome;
pub use import_findings::{
    FindingOutcome, FindingRecord, ImportedFinding, ReviewImported, ReviewRecord,
};
pub use import_list::{ListOutcome, Passed};
pub use import_memory::MemoryOutcome;
pub use membership::{Member, PassedOver, Place, Placed};
pub use memory::{Memory, Remembered};
pub use next::Next;
pub use notifications::Notification;
pub use read::{
    CheckView, CommentRole, CommentView, Direction, GateView, IssueView, LinkView, Settled,
    shown_key,
};
pub use ready::{Queue, Ready, Snoozed};
pub use record::{
    CheckRecord, CommentRecord, ExportedFinding, IssueRecord, LinkRecord, ListRecord, MemberRecord,
    MemoryRecord, list_source, tm_source,
};
pub use schemes::Schemes;
pub use session::{RecentSession, SessionPlace, SessionWork};
pub use shortlist::{Shortlist, ShortlistEdit};
pub use trekker::{TrekkerExport, TrekkerImported, read_trekker};
pub use undo::{Restore, Target, UndoPlan};
pub use validate::{refused_move, settable};
pub use watch::Watch;

/// How long a writer waits for another writer before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The widest UTC offset jiff can represent, ±25:59.
const MAX_OFFSET_MIN: u16 = 25 * 60 + 59;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(
        "the store is busy: another process holds the write lock, possibly for a rebuild; retry"
    )]
    Busy(#[source] rusqlite::Error),
    #[error("Issue {0} does not exist")]
    UnknownIssue(Uuid),
    #[error("Issue {0} already exists")]
    DuplicateIssue(Uuid),
    #[error("Project {0} does not exist")]
    UnknownProject(ProjectId),
    #[error("Project {0} already exists")]
    DuplicateProject(ProjectId),
    #[error("Short-list {0} does not exist")]
    UnknownShortlist(Uuid),
    #[error("Short-list {0} already exists")]
    DuplicateShortlist(Uuid),
    #[error("Short-list {list} belongs to Project {expected}, not {found}")]
    ShortlistMismatch {
        list: Uuid,
        expected: ProjectId,
        found: ProjectId,
    },
    #[error("no Short-list in this Project is named {0}")]
    ShortlistNotFound(String),
    #[error("memory {0} does not exist")]
    UnknownMemory(Uuid),
    #[error("memory {0} already exists")]
    DuplicateMemory(Uuid),
    #[error("memory {memory} belongs to Project {expected}, not {found}")]
    MemoryMismatch {
        memory: Uuid,
        expected: ProjectId,
        found: ProjectId,
    },
    #[error("Finding {0} does not exist")]
    UnknownFinding(Uuid),
    #[error("Finding {0} already exists")]
    DuplicateFinding(Uuid),
    #[error("Finding {finding} belongs to Project {expected}, not {found}")]
    FindingMismatch {
        finding: Uuid,
        expected: ProjectId,
        found: ProjectId,
    },
    #[error("no memory in this Project holds the key {0}")]
    MemoryNotFound(String),
    #[error("{} memories in this Project hold the key {key}; name one by its id", ids.len())]
    MemoryKeyShared { key: String, ids: Vec<Uuid> },
    #[error("{count} Short-lists in this Project are named {name}; rename one first")]
    ShortlistNameShared { name: String, count: usize },
    #[error("Short-list {name} already holds its size of {size}")]
    ShortlistFull { name: String, size: u64 },
    #[error("Issue {issue} cannot go on a Short-list there: {reason}")]
    CannotJoin { issue: Named, reason: String },
    #[error("Issue {0} is on no Short-list")]
    NotOnShortlist(Named),
    #[error("Project key {key} belongs to Project {project}")]
    KeyTaken { key: String, project: ProjectId },
    #[error("a Project operation's subject {subject} must be its own Project {project}")]
    SubjectNotProject { subject: Uuid, project: ProjectId },
    #[error(
        "Project {key} can take no more Issues: operation {op_id} gave it the highest Key number"
    )]
    KeysExhausted { key: String, op_id: Uuid },
    #[error("{} is not a tm store", .0.display())]
    NotAStore(std::path::PathBuf),
    #[error("the store is read-only; check the permissions of the file and its directory")]
    ReadOnly,
    #[error("this store belongs to Workspace {stored}, not {given}")]
    WorkspaceMismatch { stored: Uuid, given: Uuid },
    #[error(
        "Workspace {workspace} already holds operations ({held}) but lacks {missing} of this export's; an export restores only into a Workspace with none"
    )]
    WorkspaceNotEmpty {
        workspace: Uuid,
        held: i64,
        missing: usize,
    },
    #[error("line {line} of the file: {reason}")]
    InvalidExport { line: usize, reason: String },
    /// review-cycle 0.53.0 matches these words, to send a review again without
    /// its Issue.
    #[error("line {line} of the file: no Issue is {reference}")]
    ImportNamesNoIssue { line: usize, reference: String },
    /// The operation on `line` of an export needs a newer tm.
    #[error("line {line} of the file: {source}")]
    NewerOperation {
        line: usize,
        #[source]
        source: OpError,
    },
    #[error("the export's operations are format {found}, and this tm reads {supported}")]
    ExportFormat { found: u16, supported: u16 },
    #[error("reading or writing an export: {0}")]
    Io(#[source] std::io::Error),
    #[error("{}: {source}", path.display())]
    Snapshot {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error("{}: the store being watched was moved or deleted ({source})", path.display())]
    StoreGone {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error(
        "line {line} of the import, {record}: {cause}; {}",
        import::kept(cause, written)
    )]
    RecordRefused {
        line: usize,
        /// The refused record's source.
        record: String,
        cause: Box<StoreError>,
        /// The batches the import wrote before it, which stay.
        written: Vec<Uuid>,
    },
    #[error("Issue {0} changed while it was being imported")]
    ImportChanged(Named),
    #[error("Issue {0}'s Claim was taken, renewed or released while it was being written")]
    ClaimChanged(Named),
    #[error("unknown field {field:?}; valid fields: {}", valid.join(", "))]
    UnknownField { field: String, valid: Vec<String> },
    #[error("{field} {reason}{}", if valid.is_empty() { String::new() } else { format!("; valid: {}", valid.join(", ")) })]
    Invalid {
        field: String,
        reason: String,
        /// The values that would be accepted, when they can be listed.
        valid: Vec<String>,
    },
    #[error("{relation} would close a cycle: {}", path.iter().map(Named::to_string).collect::<Vec<_>>().join(" -> "))]
    Cycle {
        /// `parent`, or the id of the Link type written.
        relation: String,
        /// From the Issue written, around the cycle and back to it.
        path: Vec<Named>,
    },
    #[error(transparent)]
    ParentType(Box<ParentType>),
    #[error("no batch {0} was written on this Replica")]
    UnknownBatch(Uuid),
    #[error("batch {batch} cannot be undone: {} was written again since", conflicts.iter().map(|c| c.field.as_str()).collect::<Vec<_>>().join(", "))]
    UndoConflict {
        batch: Uuid,
        conflicts: Vec<undo::Restore>,
    },
    #[error("batch {batch} cannot be undone: {reason}")]
    CannotUndo { batch: Uuid, reason: String },
    #[error("Issue {from} holds no {link_type} Link to {to}")]
    NotLinked {
        link_type: String,
        from: Box<Named>,
        to: Box<Named>,
    },
    #[error("only an Agent can take a Claim, and {actor} writes as a human")]
    NoAgent { actor: String },
    #[error("Issue {issue} is held by {} for {}{}", holder.taker(), holder.on_behalf_of, holder.expires_ms.map_or_else(String::new, |ms| format!(", expiring at {ms} ms")))]
    AlreadyClaimed { issue: Named, holder: Box<Claim> },
    #[error("Issue {issue} is protected ({field}): {} holds it for {}{}", holder.taker(), holder.on_behalf_of, holder.expires_ms.map_or_else(String::new, |ms| format!(", expiring at {ms} ms")))]
    Protected {
        issue: Named,
        field: String,
        holder: Box<Claim>,
    },
    #[error("Issue {issue}'s {} changed after version {based_on}, so nothing was written; it is at version {version}", current.keys().cloned().collect::<Vec<_>>().join(" and "))]
    Stale {
        issue: Named,
        based_on: i64,
        version: i64,
        current: BTreeMap<String, serde_json::Value>,
    },
    #[error("Claim {claim} does not hold Issue {issue}; {holder}")]
    NotClaimHolder {
        issue: Named,
        claim: Uuid,
        holder: Holder,
    },
    #[error(
        "Issue {issue} is missing {}: {}",
        target.as_ref().map_or_else(|| "required fields".to_owned(), |status| format!("fields it needs in {status}")),
        fields.join(", ")
    )]
    MissingFields {
        issue: Named,
        fields: Vec<String>,
        /// The Status that requires them, or those not every Issue needs.
        target: Option<String>,
    },
    #[error("Issue {issue} belongs to Project {expected}, not {found}")]
    ProjectMismatch {
        issue: Named,
        expected: ProjectId,
        found: ProjectId,
    },
    #[error(transparent)]
    Op(#[from] OpError),
    #[error("the system clock cannot be used: {0}")]
    Clock(String),
    #[error(
        "the store was written by a newer tm (format {found}, this tm reads {supported}); upgrade tm"
    )]
    NewerStore { found: i64, supported: i64 },
    #[error(
        "the store's log was written by a different build of tm, before its format last changed; recreate the store"
    )]
    FormatChanged,
    #[error(
        "the Snapshot was published by a different build of tm (projection {found}, this tm reads {expected})"
    )]
    SnapshotVersion { found: i64, expected: i64 },
    #[error("the operation at log position {seq} cannot be replayed: {source}")]
    Replay {
        seq: i64,
        /// `None` when the stored id itself is unreadable.
        op_id: Option<Uuid>,
        #[source]
        source: Box<StoreError>,
    },
    #[error("the store is corrupt: {0}")]
    Corrupt(String),
    #[error("SQLite error: {0}")]
    Sqlite(rusqlite::Error),
    #[error(transparent)]
    Filter(#[from] FilterError),
}

/// An Issue as an error names it: by its Key, else by the import record
/// that created it, else by its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub id: Uuid,
    pub key: Option<String>,
    /// The `source` of the record an import created the Issue from, which
    /// the file being imported holds where a Key or id would mean nothing.
    pub source: Option<String>,
}

impl From<Uuid> for Named {
    fn from(id: Uuid) -> Self {
        Self {
            id,
            key: None,
            source: None,
        }
    }
}

/// A child under a parent whose type its own type does not list.
#[derive(Debug, thiserror::Error)]
#[error(
    "{} has type {child_type}, which {}, so {parent} of {} cannot be its parent",
    child.as_ref().map_or_else(|| "the new Issue".to_owned(), ToString::to_string),
    tm_core::scheme::parent_rule(allowed),
    parent_type.as_ref().map_or_else(|| "no type".to_owned(), |t| format!("type {t}"))
)]
pub struct ParentType {
    /// `None` for an Issue not yet created.
    pub child: Option<Named>,
    pub child_type: String,
    pub parent: Named,
    pub parent_type: Option<String>,
    pub allowed: Vec<String>,
}

impl std::fmt::Display for Named {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.key, &self.source) {
            (Some(key), _) => f.write_str(key),
            (None, Some(source)) => f.write_str(source),
            (None, None) => self.id.fmt(f),
        }
    }
}

impl StoreError {
    /// Whether this failure is evidence that the store is damaged, rather
    /// than of what this process or its disk could do. Anything not named here
    /// is not: a person may replace a store called damaged.
    #[must_use]
    pub fn is_damage(&self) -> bool {
        match self {
            Self::Corrupt(_) | Self::NotAStore(_) => true,
            Self::Replay { source, .. } => source.is_damage(),
            // SQLite's code for a statement it cannot run. tm's own are right
            // for a sound store, so the schema or a full-text table is not.
            Self::Sqlite(rusqlite::Error::SqliteFailure(err, _))
                if err.extended_code.get() == rusqlite::ffi::SQLITE_ERROR =>
            {
                true
            }
            err => err.is_malformed(),
        }
    }

    /// The table this failure found missing, when [`Store::rebuild`] makes
    /// it again from the log; never the log's own tables.
    #[must_use]
    pub fn missing_table(&self) -> Option<&str> {
        let Self::Sqlite(rusqlite::Error::SqliteFailure(_, Some(message))) = self else {
            return None;
        };
        let table = message.strip_prefix("no such table: ")?;
        // A trigger names the table it reaches with its schema.
        let table = table.strip_prefix("main.").unwrap_or(table);
        let dropped = format!("DROP TABLE IF EXISTS {table};");
        schema::DROP_PROJECTIONS.contains(&dropped).then_some(table)
    }

    /// This error with `name` applied to each Issue it names.
    fn map_named(self, mut name: impl FnMut(Named) -> Named) -> Self {
        match self {
            Self::Cycle { relation, path } => Self::Cycle {
                relation,
                path: path.into_iter().map(name).collect(),
            },
            Self::ParentType(mut refusal) => {
                refusal.child = refusal.child.map(&mut name);
                refusal.parent = name(refusal.parent);
                Self::ParentType(refusal)
            }
            Self::MissingFields {
                issue,
                fields,
                target,
            } => Self::MissingFields {
                issue: name(issue),
                fields,
                target,
            },
            Self::ImportChanged(issue) => Self::ImportChanged(name(issue)),
            Self::NotOnShortlist(issue) => Self::NotOnShortlist(name(issue)),
            Self::CannotJoin { issue, reason } => Self::CannotJoin {
                issue: name(issue),
                reason,
            },
            Self::ClaimChanged(issue) => Self::ClaimChanged(name(issue)),
            Self::NotLinked {
                link_type,
                from,
                to,
            } => Self::NotLinked {
                link_type,
                from: Box::new(name(*from)),
                to: Box::new(name(*to)),
            },
            Self::AlreadyClaimed { issue, holder } => Self::AlreadyClaimed {
                issue: name(issue),
                holder,
            },
            Self::Protected {
                issue,
                field,
                holder,
            } => Self::Protected {
                issue: name(issue),
                field,
                holder,
            },
            Self::Stale {
                issue,
                based_on,
                version,
                current,
            } => Self::Stale {
                issue: name(issue),
                based_on,
                version,
                current,
            },
            Self::NotClaimHolder {
                issue,
                claim,
                holder,
            } => Self::NotClaimHolder {
                issue: name(issue),
                claim,
                holder,
            },
            Self::ProjectMismatch {
                issue,
                expected,
                found,
            } => Self::ProjectMismatch {
                issue: name(issue),
                expected,
                found,
            },
            other => other,
        }
    }

    /// This error with each Issue it names given its Key, read from `conn`
    /// once the refused write rolled back, so a Key the write would have
    /// assigned is never named. Past a Key that cannot be read, the rest keep
    /// their ids.
    fn named(self, conn: &Connection) -> Self {
        if !conn.is_autocommit() {
            return self;
        }
        let mut readable = true;
        self.map_named(|issue| {
            if readable {
                match project::key_of(conn, issue.id) {
                    Ok(key) => return Named { key, ..issue },
                    Err(_) => readable = false,
                }
            }
            issue
        })
    }

    /// This error with `issue`, which an import created from the record
    /// `source`, named by that record.
    pub(crate) fn sourced(self, issue: Uuid, source: &str) -> Self {
        self.map_named(|named| {
            if named.id == issue {
                Named {
                    key: None,
                    source: Some(source.to_owned()),
                    ..named
                }
            } else {
                named
            }
        })
    }

    /// Whether opening an existing store failed because this process may not
    /// open it, as in a sandbox that denies every write. SQLite reports a
    /// missing file the same way, so the caller checks it exists first.
    #[must_use]
    pub fn is_refused(&self) -> bool {
        match self {
            Self::ReadOnly => true,
            Self::Sqlite(err) => err.sqlite_error_code() == Some(ErrorCode::CannotOpen),
            _ => false,
        }
    }

    /// Whether SQLite found the database file itself damaged.
    #[must_use]
    pub fn is_malformed(&self) -> bool {
        let code = match self {
            Self::Sqlite(err) => err.sqlite_error_code(),
            _ => None,
        };
        matches!(
            code,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        )
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) {
            Self::Busy(err)
        } else {
            Self::Sqlite(err)
        }
    }
}

/// Wall time as the writer sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallTime {
    pub utc_ms: i64,
    pub offset_min: i16,
}

pub trait Clock {
    /// # Errors
    ///
    /// A description of why the time or the local offset cannot be read.
    fn now(&self) -> Result<WallTime, String>;

    /// The UTC time alone, for reads, which need no local offset.
    ///
    /// # Errors
    ///
    /// A description of why the time cannot be read.
    fn utc_ms(&self) -> Result<i64, String> {
        self.now().map(|now| now.utc_ms)
    }
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Result<WallTime, String> {
        let zone = jiff::tz::TimeZone::try_system().map_err(|err| err.to_string())?;
        let now = jiff::Timestamp::now();
        let offset = zone.to_offset(now).seconds() / 60;
        Ok(WallTime {
            utc_ms: now.as_millisecond(),
            offset_min: i16::try_from(offset).expect("jiff offsets stay within ±25:59"),
        })
    }

    // Skips the system time zone, so a broken TZ fails writes but not reads.
    fn utc_ms(&self) -> Result<i64, String> {
        Ok(jiff::Timestamp::now().as_millisecond())
    }
}

/// A logged operation replay skipped because its content did not fit, or a
/// create it applied without the Key it was assigned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unapplied {
    pub seq: i64,
    pub op_id: Uuid,
    pub reason: String,
}

impl Unapplied {
    /// A take or release another won, which sync makes ordinary, rather
    /// than an operation that does not fit.
    #[must_use]
    pub fn is_lost_claim(&self) -> bool {
        self.reason.starts_with(claim::LOST)
    }
}

/// A change to write, before the store stamps it with identity and time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub actor: Actor,
    pub project: ProjectId,
    pub subject: Uuid,
    pub change: Change,
}

/// One draft for each of `changes` to the record `subject`.
pub(crate) fn drafts(
    actor: &Actor,
    project: ProjectId,
    subject: Uuid,
    changes: Vec<Change>,
) -> Vec<Draft> {
    changes
        .into_iter()
        .map(|change| Draft {
            actor: actor.clone(),
            project,
            subject,
            change,
        })
        .collect()
}

/// Where an imported change came from, and when it happened there (ADR 0013).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub source: String,
    pub at: WallTime,
}

pub struct Store {
    conn: Connection,
    clock: Box<dyn Clock + Send>,
    schemes: Schemes,
    opened: bool,
    last_write: Option<LastWrite>,
    /// Operations this connection has committed since it opened.
    appended: usize,
    place: Workplace,
}

/// What a write that can set a protected field wrote, and the live Claims a
/// human's or a forced write went past, for the caller to warn of.
#[derive(Debug)]
#[must_use = "a passed Claim is lost unless the caller warns of it"]
pub struct Written<T> {
    inner: T,
    passed: Vec<Claim>,
}

impl<T> Written<T> {
    /// What was written, the Claims it went past added to `passed`: the one
    /// way out, so a caller cannot take what was written and leave the
    /// Claims behind.
    pub fn into_inner(self, passed: &mut impl Extend<Claim>) -> T {
        passed.extend(self.passed);
        self.inner
    }

    /// What a write that cannot pass a Claim wrote.
    fn unpassed(self) -> T {
        debug_assert!(
            self.passed.is_empty(),
            "a write that cannot pass a Claim passed {:?}",
            self.passed
        );
        self.inner
    }

    fn map<U>(self, f: impl FnOnce(T) -> U) -> Written<U> {
        Written {
            inner: f(self.inner),
            passed: self.passed,
        }
    }
}

/// Where the writer works: the directory a session's resume command names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workplace {
    pub dir: Option<String>,
    /// Each harness and the session its variables name here.
    pub harnesses: Vec<(String, String)>,
}

/// How one write is made; the default is a plain write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteOptions {
    /// Lets an Agent write past another session's Claim, as `--force` asks.
    pub force: bool,
    /// The version the write was judged from, of the one Issue its drafts
    /// write; a write that sets this or `claim` writes exactly one Issue. It
    /// refuses the write when a field the drafts set changed since.
    pub based_on: Option<i64>,
    /// The Claim, expiry included, the write was judged from, of that Issue;
    /// `Some(None)` means it was read unclaimed.
    pub claim: Option<Option<Claim>>,
}

/// How a Claim is taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taking {
    /// How long it lasts without renewal; none holds until released.
    pub ttl_ms: Option<u64>,
    /// The git branch it records.
    pub branch: Option<String>,
    /// The files it covers, as `tm_core::paths` keeps them.
    pub paths: Vec<String>,
}

impl From<Option<u64>> for Taking {
    fn from(ttl_ms: Option<u64>) -> Self {
        Self {
            ttl_ms,
            ..Self::default()
        }
    }
}

/// Whether undoing the last batch this Store wrote would succeed, as tried
/// inside its write; it holds only while nothing has been written since.
#[derive(Debug, Clone, Copy)]
struct LastWrite {
    batch: Uuid,
    undoable: bool,
    data_version: i64,
    max_seq: i64,
}

impl Drop for Store {
    fn drop(&mut self) {
        // Best effort: a failed optimize costs query planning, never data.
        // A store that failed to open, and a Snapshot, are left as found.
        if self.opened {
            // Skipped, not waited for, while another process writes.
            let _ = self.conn.busy_timeout(Duration::ZERO);
            let _ = self.conn.execute_batch("PRAGMA optimize");
        }
    }
}

impl Store {
    /// Opens or creates the store at `path`, rebuilding the projections when
    /// they are missing or from another `PROJECTION_VERSION`.
    ///
    /// # Errors
    ///
    /// [`StoreError::NewerStore`] for a store this binary cannot read,
    /// [`StoreError::Corrupt`] when its metadata is inconsistent,
    /// [`StoreError::Replay`] when the log cannot be rebuilt, or
    /// [`StoreError::Busy`].
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Self::open_with_clock(path, Box::new(SystemClock))
    }

    /// [`Store::open`] with an injected clock.
    ///
    /// # Errors
    ///
    /// As [`Store::open`].
    pub fn open_with_clock(path: &Path, clock: Box<dyn Clock + Send>) -> Result<Self, StoreError> {
        Self::setup(Connection::open(path)?, clock)
    }

    /// Opens Workspace `workspace`'s store, which must already exist. A
    /// read-only look first refuses a file that is not a tm store, a store of
    /// another Workspace and one whose format this tm cannot read, so none of
    /// them is written to; reading a WAL database can still leave SQLite's
    /// `-shm` beside it. A store with no Workspace recorded yet, as an
    /// interrupted create leaves it, is given this one.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotAStore`] for a file that is not SQLite or holds no tm
    /// metadata, [`StoreError::WorkspaceMismatch`], [`StoreError::NewerStore`],
    /// [`StoreError::Corrupt`], [`StoreError::ReadOnly`], or as
    /// [`Store::open`].
    pub fn open_existing(path: &Path, workspace: Uuid) -> Result<Self, StoreError> {
        // SQLite falls back to read-only when the file cannot be written, and
        // fails once it needs a `-shm` or `-wal` the directory cannot hold. A
        // file moved or deleted while open fails as read-only too, but is not
        // a permissions problem.
        const DBMOVED: std::ffi::c_int = 1032;
        let read_only = |err: StoreError| match err {
            StoreError::Sqlite(rusqlite::Error::SqliteFailure(ref failure, _))
                if failure.code == ErrorCode::ReadOnly
                    && failure.extended_code.get() != DBMOVED =>
            {
                StoreError::ReadOnly
            }
            other => other,
        };
        Self::check_existing(path, workspace).map_err(read_only)?;
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        if conn.is_readonly(MAIN_DB)? {
            return Err(StoreError::ReadOnly);
        }
        let mut store = Self::setup(conn, Box::new(SystemClock)).map_err(read_only)?;
        store.set_workspace_id(workspace).map_err(read_only)?;
        Ok(store)
    }

    fn check_existing(path: &Path, workspace: Uuid) -> Result<(), StoreError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Self::check(&conn, path, workspace)
    }

    /// Whether `conn` holds Workspace `workspace`'s tm store in a format
    /// this build reads, checked without writing.
    fn check(conn: &Connection, path: &Path, workspace: Uuid) -> Result<(), StoreError> {
        let not_a_store = || StoreError::NotAStore(path.to_path_buf());
        let has_meta: bool = match conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'meta')",
            [],
            |row| row.get(0),
        ) {
            Ok(found) => found,
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::NotADatabase) => {
                return Err(not_a_store());
            }
            Err(err) => return Err(err.into()),
        };
        if !has_meta {
            return Err(not_a_store());
        }
        let malformed = |what: &'static str| {
            move |err: rusqlite::Error| match err {
                rusqlite::Error::InvalidColumnType(..) => {
                    StoreError::Corrupt(format!("the store's {what} is malformed"))
                }
                other => other.into(),
            }
        };
        let format: Option<i64> = conn
            .query_row("SELECT v FROM meta WHERE k = 'format'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(malformed("format"))?;
        let Some(format) = format else {
            return Err(not_a_store());
        };
        if format > schema::STORE_FORMAT {
            return Err(StoreError::NewerStore {
                found: format,
                supported: schema::STORE_FORMAT,
            });
        }
        if format < 1 {
            return Err(StoreError::Corrupt(format!(
                "unknown store format {format}"
            )));
        }
        // Every store tm has set up guards its log with these triggers; a view
        // or virtual table cannot carry them. Without them this is another
        // program's database, or a store that lost its source of truth, and
        // setup would write to it.
        let guarded_log: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_schema
             WHERE type = 'trigger' AND tbl_name = 'ops'
               AND name IN ('ops_immutable', 'ops_append_only')",
            [],
            |row| row.get(0),
        )?;
        if guarded_log != 2 {
            return Err(StoreError::Corrupt(
                "the store's operation log is missing or not tm's".into(),
            ));
        }
        let stored: Option<Vec<u8>> = conn
            .query_row("SELECT v FROM meta WHERE k = 'workspace_id'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(malformed("Workspace id"))?;
        if let Some(bytes) = stored {
            let stored = uuid_from(&bytes)?;
            if stored != workspace {
                return Err(StoreError::WorkspaceMismatch {
                    stored,
                    given: workspace,
                });
            }
        }
        Ok(())
    }

    fn setup(conn: Connection, clock: Box<dyn Clock + Send>) -> Result<Self, StoreError> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // `synchronous=NORMAL` can lose the last writes on power loss but never
        // corrupts; the bundled build defaults to FULL and foreign keys on, so
        // both are set explicitly.
        // `recursive_triggers` makes `INSERT OR REPLACE` fire the log's DELETE
        // trigger; without it a replace silently rewrites a stored operation.
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA recursive_triggers = ON;",
        )?;
        Self::collate(&conn)?;
        let mut store = Self {
            conn,
            clock,
            schemes: Schemes::one(Scheme::built_in()),
            opened: false,
            last_write: None,
            appended: 0,
            place: Workplace::default(),
        };
        store.init()?;
        store.opened = true;
        Ok(store)
    }

    /// People are typed by hand, so filters and sorts compare them ignoring
    /// case; SQLite's NOCASE folds only A to Z. Uppercasing first makes ß
    /// match SS and final sigma match sigma.
    fn collate(conn: &Connection) -> Result<(), StoreError> {
        conn.create_collation(query::FOLD, |a, b| {
            let fold = |s: &str| s.to_uppercase().to_lowercase();
            fold(a).cmp(&fold(b))
        })?;
        Ok(())
    }

    /// Replaces the Scheme every Project's writes are checked against and
    /// reads are labelled with. The projection does not depend on it, so no
    /// rebuild follows.
    #[must_use]
    pub fn with_scheme(self, scheme: impl Into<Arc<Scheme>>) -> Self {
        self.with_schemes(Schemes::one(scheme))
    }

    /// [`Self::with_scheme`], with a Scheme per Project.
    #[must_use]
    pub fn with_schemes(mut self, schemes: Schemes) -> Self {
        self.schemes = schemes;
        self.last_write = None;
        self
    }

    #[must_use]
    pub const fn schemes(&self) -> &Schemes {
        &self.schemes
    }

    /// The Scheme of `issue`'s Project; the Workspace's for an Issue the
    /// store does not hold.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn scheme_of(&self, issue: Uuid) -> Result<Arc<Scheme>, StoreError> {
        self.schemes.of_issue(&self.conn, issue).map(Arc::clone)
    }

    /// Where later writes are made from: a write in a session records `dir`
    /// for it.
    #[must_use]
    pub fn working_in(mut self, place: Workplace) -> Self {
        self.place = place;
        self
    }

    fn init(&mut self) -> Result<(), StoreError> {
        log::upgrade(&mut self.conn)?;
        if self.is_set_up()? {
            // Creates tables and indexes an older build lacked, never columns;
            // with nothing to create it takes no lock.
            self.conn.execute_batch(schema::LOG)?;
            log::drop_replaced_index(&self.conn)?;
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(schema::LOG)?;
        let format: Option<i64> = tx
            .query_row("SELECT v FROM meta WHERE k = 'format'", [], |row| {
                row.get(0)
            })
            .optional()?;
        match format {
            Some(found) if found > schema::STORE_FORMAT => {
                return Err(StoreError::NewerStore {
                    found,
                    supported: schema::STORE_FORMAT,
                });
            }
            Some(found) if found < 1 => {
                return Err(StoreError::Corrupt(format!("unknown store format {found}")));
            }
            Some(_) => {}
            None => {
                tx.execute(
                    "INSERT INTO meta (k, v) VALUES ('format', ?1)",
                    [schema::STORE_FORMAT],
                )?;
            }
        }
        let has_ops: bool =
            tx.query_row("SELECT EXISTS (SELECT 1 FROM ops)", [], |row| row.get(0))?;
        let has_replica: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE k = 'replica_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_replica {
            if has_ops {
                return Err(StoreError::Corrupt(
                    "the Replica identity is missing from a store that has operations".into(),
                ));
            }
            tx.execute(
                "INSERT INTO meta (k, v) VALUES ('replica_id', ?1)",
                [Uuid::now_v7().as_bytes()],
            )?;
        }
        // Raised to this Replica's own maximum only: another's clock may be
        // far ahead, so only a pull or a restore decides how much to adopt.
        tx.execute(
            "INSERT INTO meta (k, v)
             SELECT 'last_hlc', coalesce(max(hlc), 0) FROM ops
             WHERE replica_id = (SELECT v FROM meta WHERE k = 'replica_id')
             ON CONFLICT (k) DO UPDATE SET v = max(v, excluded.v)",
            [],
        )?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        tx.commit()?;
        if version != schema::PROJECTION_VERSION {
            self.rebuild()?;
        }
        Ok(())
    }

    /// Read access for queries; writes go through [`Store::append`], and
    /// triggers refuse changes to stored operations.
    #[must_use]
    pub const fn connection(&self) -> &Connection {
        &self.conn
    }

    /// This store's Replica identity, generated once.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] if the stored id is malformed.
    pub fn replica_id(&self) -> Result<Uuid, StoreError> {
        let bytes: Vec<u8> =
            self.conn
                .query_row("SELECT v FROM meta WHERE k = 'replica_id'", [], |row| {
                    row.get(0)
                })?;
        uuid_from(&bytes)
    }

    /// The Workspace this store belongs to, once recorded. Every Replica of a
    /// Workspace shares it, unlike [`Store::replica_id`].
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] if the stored id is malformed.
    pub fn workspace_id(&self) -> Result<Option<Uuid>, StoreError> {
        let bytes: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT v FROM meta WHERE k = 'workspace_id'", [], |row| {
                row.get(0)
            })
            .optional()?;
        bytes.map(|bytes| uuid_from(&bytes)).transpose()
    }

    /// Records the Workspace this store belongs to, once: a store never moves
    /// between Workspaces.
    ///
    /// # Errors
    ///
    /// [`StoreError::WorkspaceMismatch`] when another id is recorded,
    /// [`StoreError::Corrupt`] if the stored id is malformed, any SQLite
    /// failure, or [`StoreError::Busy`].
    pub fn set_workspace_id(&mut self, id: Uuid) -> Result<(), StoreError> {
        let stored = |conn: &Connection| -> Result<Option<Uuid>, StoreError> {
            conn.query_row("SELECT v FROM meta WHERE k = 'workspace_id'", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .optional()?
            .map(|bytes| uuid_from(&bytes))
            .transpose()
        };
        // Read first, so opening a store that holds the id waits on no writer.
        if stored(&self.conn)?.is_some_and(|stored| stored == id) {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match stored(&tx)? {
            Some(stored) if stored == id => return Ok(()),
            Some(stored) => return Err(StoreError::WorkspaceMismatch { stored, given: id }),
            None => {
                tx.execute(
                    "INSERT INTO meta (k, v) VALUES ('workspace_id', ?1)",
                    [id.as_bytes()],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// [`Store::append_all`] for a single change.
    ///
    /// # Errors
    ///
    /// As [`Store::append_all`].
    pub fn append(&mut self, draft: Draft) -> Result<Written<Op>, StoreError> {
        Ok(self.append_all(vec![draft])?.map(|mut ops| ops.remove(0)))
    }

    /// Creates a Project. Its key is accepted in any case and stored uppercase.
    ///
    /// # Errors
    ///
    /// [`StoreError::Op`] for a malformed key, [`StoreError::KeyTaken`] when
    /// any Project holds or once held the key, or as [`Store::append_all`].
    pub fn create_project(
        &mut self,
        actor: &Actor,
        key: &str,
        name: &str,
    ) -> Result<(ProjectId, Op), StoreError> {
        let project = ProjectId::new();
        let op = self.append(Draft {
            actor: actor.clone(),
            project,
            subject: project.uuid(),
            change: Change::CreateProject {
                key: key.to_ascii_uppercase(),
                name: name.to_owned(),
            },
        })?;
        Ok((project, op.unpassed()))
    }

    /// Gives a Project a new key, name or both. Its old key keeps resolving to
    /// it and is never given to another Project.
    ///
    /// # Errors
    ///
    /// As [`Store::create_project`], or [`StoreError::UnknownProject`].
    pub fn rename_project(
        &mut self,
        actor: &Actor,
        project: ProjectId,
        key: Option<&str>,
        name: Option<&str>,
    ) -> Result<Op, StoreError> {
        self.append(Draft {
            actor: actor.clone(),
            project,
            subject: project.uuid(),
            change: Change::RenameProject {
                key: key.map(str::to_ascii_uppercase),
                name: name.map(str::to_owned),
            },
        })
        .map(Written::unpassed)
    }

    /// The Project holding `key` now or in the past, matched without case.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn project_by_key(&self, key: &str) -> Result<Option<ProjectId>, StoreError> {
        project::key_holder(&self.conn, &key.to_ascii_uppercase())
    }

    /// The key a Project holds now.
    ///
    /// # Errors
    ///
    /// Any SQLite failure.
    pub fn project_key(&self, project: ProjectId) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT key FROM projects WHERE id = ?1",
                [project.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The Issue a Key names, matched without case. Any key its Project holds
    /// or held finds it, so `CPL-42` still resolves after `CPL` becomes `KERN`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] when `key` is not written as a Key, any SQLite
    /// failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn issue_by_key(&self, key: &str) -> Result<Option<Uuid>, StoreError> {
        let upper = key.to_ascii_uppercase();
        let (prefix, number) =
            tm_core::project::parse_issue_key(&upper).ok_or_else(|| StoreError::Invalid {
                field: "key".into(),
                reason: format!("{key:?} is not a Key such as CPL-42"),
                valid: Vec::new(),
            })?;
        let Some(project) = project::key_holder(&self.conn, prefix)? else {
            return Ok(None);
        };
        project::issue_by_number(&self.conn, project, number)
    }

    /// The Issues an id at an import's source names, matched without case:
    /// `TREK-114`, or the whole source, for the Issue imported as
    /// `trekker:TREK-114`.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn issues_by_import_id(&self, id: &str) -> Result<Vec<Uuid>, StoreError> {
        let (sql, params) = query::by_import_id(id);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        let mut found = Vec::new();
        for issue in rows {
            let id = uuid_from(&issue?)?;
            if !found.contains(&id) {
                found.push(id);
            }
        }
        Ok(found)
    }

    /// The Issues `word` names outright, by Key or by an id they were
    /// imported from.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn issues_named(&self, word: &str) -> Result<Vec<Uuid>, StoreError> {
        let mut named = match self.issue_by_key(word) {
            Ok(found) => Vec::from_iter(found),
            Err(StoreError::Invalid { .. }) => Vec::new(),
            Err(err) => return Err(err),
        };
        for id in self.issues_by_import_id(word)? {
            if !named.contains(&id) {
                named.push(id);
            }
        }
        // An operation this tm could not apply names an Issue it cannot show.
        let shown = self.issues(&named)?;
        Ok(shown.into_iter().map(|view| view.id).collect())
    }

    /// The Issues imported from an id written exactly so: `cpl-482` for the
    /// Issue imported as `beads:cpl-482`, which `CPL-482` does not name.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn issues_imported_as(&self, id: &str) -> Result<Vec<Uuid>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT issue_id FROM ops
             WHERE kind = 'create' AND source IS NOT NULL
               AND lower(substr(source, instr(source, ':') + 1)) = lower(?1)
               AND substr(source, instr(source, ':') + 1) = ?1",
        )?;
        let rows = stmt.query_map([id], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|issue| uuid_from(&issue?)).collect()
    }

    /// When the Project was created, in Unix milliseconds.
    ///
    /// # Errors
    ///
    /// Any SQLite failure.
    pub fn project_created_ms(&self, project: ProjectId) -> Result<Option<i64>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT created_ms FROM projects WHERE id = ?1",
                [project.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The comments, with their Issues, an import's comment id names without
    /// case, read against the Issue's source so either id may hold a `#`.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn comments_by_import_id(&self, id: &str) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
        // Sought by the id's last `#` segment, which every match ends with,
        // then held to the Issue's source; CROSS JOIN keeps that order.
        let last = id.rsplit('#').next().unwrap_or(id);
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT c.issue_id, c.op_id FROM ops c CROSS JOIN ops i
             WHERE c.kind = 'comment' AND c.source IS NOT NULL
               AND lower(substr(c.source, length(rtrim(c.source, replace(c.source, '#', ''))) + 1))
                 = lower(?2)
               AND i.issue_id = c.issue_id AND +i.kind = 'create' AND i.source IS NOT NULL
               AND lower(c.source) = lower(i.source || '#' || ?1)",
        )?;
        let rows = stmt.query_map([id, last], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.map(|row| {
            let (issue, comment) = row?;
            Ok((uuid_from(&issue)?, uuid_from(&comment)?))
        })
        .collect()
    }

    /// Creates an Issue of `issue_type` titled `title`, as [`NewIssue`] does.
    ///
    /// # Errors
    ///
    /// As [`Store::append_all`].
    pub fn create_issue(
        &mut self,
        actor: &Actor,
        project: ProjectId,
        issue_type: &str,
        title: &str,
    ) -> Result<(Uuid, Vec<Op>), StoreError> {
        let new = NewIssue {
            issue_type: Some(issue_type.to_owned()),
            title: Some(title.to_owned()),
            ..NewIssue::default()
        };
        let (written, created) = self.create(actor, project, &new)?;
        Ok((created.issue, written.unpassed()))
    }

    /// Links `from` to `to`: "`from` blocks `to`" for `blocks`. The Link is
    /// filed under its canonical source, so the same Link written from either
    /// end is one Link (ADR 0009).
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] for an unknown type or an Issue joined to
    /// itself, [`StoreError::UnknownIssue`], [`StoreError::Cycle`] for a
    /// `blocks` Link that would close a cycle, or as [`Store::append_all`].
    pub fn link(
        &mut self,
        actor: &Actor,
        link_type: &str,
        from: Uuid,
        to: Uuid,
    ) -> Result<Op, StoreError> {
        let draft = self.link_draft(actor.clone(), link_type, from, to, true)?;
        self.append(draft).map(Written::unpassed)
    }

    /// Removes the Link [`Store::link`] would add.
    ///
    /// # Errors
    ///
    /// As [`Store::link`], except that a held Link of any type can be removed.
    pub fn unlink(
        &mut self,
        actor: &Actor,
        link_type: &str,
        from: Uuid,
        to: Uuid,
    ) -> Result<Op, StoreError> {
        let draft = self.link_draft(actor.clone(), link_type, from, to, false)?;
        self.append(draft).map(Written::unpassed)
    }

    /// [`Store::unlink`], refused with [`StoreError::NotLinked`] and nothing
    /// written unless the Link is held when the write begins.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotLinked`], or as [`Store::unlink`].
    pub fn unlink_held(
        &mut self,
        actor: &Actor,
        link_type: &str,
        from: Uuid,
        to: Uuid,
    ) -> Result<Op, StoreError> {
        let draft = self.link_draft(actor.clone(), link_type, from, to, false)?;
        let (source, target) = tm_core::link::link_type(link_type)
            .map_or((from, to), |def| tm_core::link::canonical(def, from, to));
        let draft = vec![(draft, None)];
        let guard = |tx: &Transaction<'_>, _| {
            if validate::has_link(tx, link_type, source, target)? {
                Ok(Vec::new())
            } else {
                Err(StoreError::NotLinked {
                    link_type: link_type.to_owned(),
                    from: Box::new(source.into()),
                    to: Box::new(target.into()),
                })
            }
        };
        let mut ops = self.append_with(draft, guard)?.unpassed();
        Ok(ops.remove(0))
    }

    fn link_draft(
        &self,
        actor: Actor,
        link_type: &str,
        from: Uuid,
        to: Uuid,
        present: bool,
    ) -> Result<Draft, StoreError> {
        let (source, target) = tm_core::link::link_type(link_type)
            .map_or((from, to), |def| tm_core::link::canonical(def, from, to));
        let Some(project) = apply::issue_project(&self.conn, source)? else {
            // A missing source holds no Link, so a type or pairing that cannot
            // be written is the error to report.
            validate::link_shape(self.schemes.here(), link_type, from, to)?;
            return Err(StoreError::UnknownIssue(source));
        };
        Ok(Draft {
            actor,
            project,
            subject: source,
            change: Change::Link {
                link_type: link_type.to_owned(),
                target,
                present,
            },
        })
    }

    /// Checks, stamps, logs and applies every draft in one `BEGIN IMMEDIATE`
    /// transaction. Required fields are checked after the whole batch, so an
    /// Issue's `create` and its required `set_field`s go in together. The
    /// batch is named by its first operation's id, which `tm undo` takes
    /// (ADR 0010).
    ///
    /// # Errors
    ///
    /// A Scheme error ([`StoreError::UnknownField`], [`StoreError::Invalid`],
    /// [`StoreError::MissingFields`]), an Issue error, [`StoreError::Op`],
    /// [`StoreError::Clock`] or [`StoreError::Busy`]; nothing is written
    /// unless every draft succeeds.
    pub fn append_all(&mut self, drafts: Vec<Draft>) -> Result<Written<Vec<Op>>, StoreError> {
        self.write(drafts, &WriteOptions::default())
    }

    /// [`Store::append_all`] as `options` asks.
    ///
    /// # Errors
    ///
    /// [`StoreError::ClaimChanged`] when the Claim `options` names has
    /// changed, [`StoreError::Stale`] when a field it wrote changed after the
    /// version `options` names, or as [`Store::append_all`].
    pub fn write(
        &mut self,
        drafts: Vec<Draft>,
        options: &WriteOptions,
    ) -> Result<Written<Vec<Op>>, StoreError> {
        let drafts = drafts.into_iter().map(|draft| (draft, None)).collect();
        self.write_with(drafts, options, |_, _| Ok(Vec::new()), true, None)
    }

    /// [`Store::append_all`] for imported changes: each operation carries its
    /// source and the time it happened there, while its clock is still this
    /// Replica's. A bare undo never picks the batch (ADR 0013).
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] for a time outside what an operation can hold,
    /// or as [`Store::append_all`].
    pub fn append_imported(
        &mut self,
        drafts: Vec<(Draft, Provenance)>,
    ) -> Result<Vec<Op>, StoreError> {
        // An imported draft is never judged against a Claim.
        self.append_with(imported(drafts)?, |_, _| Ok(Vec::new()))
            .map(Written::unpassed)
    }

    /// [`Store::write_with`] with the default options, committed.
    fn append_with(
        &mut self,
        drafts: Vec<(Draft, Option<Provenance>)>,
        guard: impl FnOnce(&Transaction<'_>, i64) -> Result<Vec<Draft>, StoreError>,
    ) -> Result<Written<Vec<Op>>, StoreError> {
        self.write_with(drafts, &WriteOptions::default(), guard, true, None)
    }

    /// The one write every other makes: [`Store::write`], rolled back instead
    /// of committed when `commit` is false, so every check runs and nothing is
    /// kept. With `undid`, the batch is recorded as that batch's undo.
    /// `guard` may refuse, or add drafts read from inside the write, given the
    /// UTC milliseconds the write is stamped with, so a Claim it judges lapsed
    /// or held is judged as the write will be.
    fn write_with(
        &mut self,
        drafts: Vec<(Draft, Option<Provenance>)>,
        options: &WriteOptions,
        guard: impl FnOnce(&Transaction<'_>, i64) -> Result<Vec<Draft>, StoreError>,
        commit: bool,
        undid: Option<Uuid>,
    ) -> Result<Written<Vec<Op>>, StoreError> {
        let _write = tracing::debug_span!("write", drafts = drafts.len(), commit).entered();
        let written = self
            .write_unnamed(drafts, options, guard, commit, undid)
            .map_err(|err| err.named(&self.conn));
        match &written {
            Ok(written) => tracing::debug!(
                ops = written.inner.len(),
                passed = written.passed.len(),
                "written"
            ),
            Err(err) => tracing::debug!(error = %err, "refused"),
        }
        written
    }

    fn write_unnamed(
        &mut self,
        mut drafts: Vec<(Draft, Option<Provenance>)>,
        options: &WriteOptions,
        guard: impl FnOnce(&Transaction<'_>, i64) -> Result<Vec<Draft>, StoreError>,
        commit: bool,
        undid: Option<Uuid>,
    ) -> Result<Written<Vec<Op>>, StoreError> {
        for (draft, _) in &drafts {
            draft.change.validate()?;
        }
        let judged = if options.based_on.is_some() || options.claim.is_some() {
            Some(judged(&drafts)?)
        } else {
            None
        };
        let now = self.now()?;
        let waited = std::time::Instant::now();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tracing::debug!(wait_us = waited.elapsed().as_micros(), "lock taken");
        if let (Some(issue), Some(held)) = (judged, &options.claim)
            && claim::current(&tx, issue)?.as_ref() != held.as_ref()
        {
            return Err(StoreError::ClaimChanged(issue.into()));
        }
        for draft in guard(&tx, now.0.utc_ms)? {
            draft.change.validate()?;
            drafts.push((draft, None));
        }
        let passed = claim::protected(&tx, &drafts, now.0.utc_ms, options.force)?;
        for passing in &passed {
            drafts.push((passing.record(&tx)?, None));
        }
        if let (Some(issue), Some(based_on)) = (judged, options.based_on) {
            let fields = version::written(&drafts, issue);
            version::check(&tx, &self.schemes, (issue, based_on), fields)?;
        }
        if let Some(writer) = claim::renewing(&drafts) {
            let claimed = claim::claimed_in(&drafts);
            let due = |held: &Claim| held.due(now.0.utc_ms) && !claimed.contains(&held.issue);
            for draft in claim::renewals(&tx, &writer, due)? {
                draft.change.validate()?;
                drafts.push((draft, None));
            }
        }
        // A batch of several writers has no one undoer to try it as. An import
        // writes a batch per record and names each, so none is probed.
        let writer = drafts
            .first()
            .map(|(first, _)| first.actor.clone())
            .filter(|writer| {
                drafts
                    .iter()
                    .all(|(draft, provenance)| draft.actor == *writer && provenance.is_none())
            });
        let undoing = undid.is_some();
        let (ops, hlc) = write_drafts(&tx, &self.schemes, drafts, (now, undoing), last_hlc(&tx)?)?;
        session::record_places(&tx, &self.place, &ops, now.0.utc_ms)?;
        if let (Some(undid), Some(first)) = (undid, ops.first()) {
            tx.execute(
                "INSERT INTO undo_batches (batch, undid) VALUES (?1, ?2)",
                [first.op_id.as_bytes(), undid.as_bytes()],
            )?;
        }
        let probed = match (commit, writer, ops.first()) {
            (true, Some(writer), Some(first)) => Some((
                first.op_id,
                undo::probe(&tx, &self.schemes, &writer, first.op_id, now, hlc)?,
            )),
            _ => None,
        };
        tx.execute(
            "UPDATE meta SET v = ?1 WHERE k = 'last_hlc'",
            [sql_int(hlc.raw())?],
        )?;
        if commit {
            tx.commit()?;
            self.appended += ops.len();
            // The write is committed; a mark that cannot be read only loses
            // the answer, never the write.
            self.last_write = probed.zip(self.write_mark().ok()).map(
                |((batch, undoable), (data_version, max_seq))| LastWrite {
                    batch,
                    undoable,
                    data_version,
                    max_seq,
                },
            );
        }
        Ok(Written {
            inner: ops,
            passed: passed.into_iter().map(|passing| passing.claim).collect(),
        })
    }

    /// What changes when anyone writes: another connection's commit moves
    /// `data_version`, and this one's moves the log's last seq.
    fn write_mark(&self) -> Result<(i64, i64), StoreError> {
        let data_version = self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?;
        Ok((data_version, self.log_end()?))
    }

    /// The log's last position: being append-only, only a committed write
    /// moves it, never one rolled back.
    ///
    /// # Errors
    ///
    /// Any SQLite failure.
    pub fn log_end(&self) -> Result<i64, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT coalesce(max(seq), 0) FROM ops", [], |row| {
                row.get(0)
            })?)
    }

    /// Whether the store is already set up for this binary. Read without the
    /// write lock, so opening such a store never waits on a writer.
    fn is_set_up(&self) -> Result<bool, StoreError> {
        let has_meta: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'meta')",
            [],
            |row| row.get(0),
        )?;
        if !has_meta {
            return Ok(false);
        }
        let (format, set_up): (Option<i64>, bool) = self.conn.query_row(
            "SELECT (SELECT v FROM meta WHERE k = 'format'),
                    (SELECT count(*) FROM meta WHERE k IN ('replica_id', 'last_hlc')) = 2",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        Ok(format == Some(schema::STORE_FORMAT) && set_up && version == schema::PROJECTION_VERSION)
    }

    /// The clock's reading, and its milliseconds as the clock counts them.
    fn now(&self) -> Result<(WallTime, u64), StoreError> {
        let now = self.clock.now().map_err(StoreError::Clock)?;
        let now_ms = check_wall(now).map_err(StoreError::Clock)?;
        Ok((now, now_ms))
    }

    /// The time in UTC milliseconds, as Claims are judged lapsed by; it reads
    /// no time zone.
    ///
    /// # Errors
    ///
    /// [`StoreError::Clock`] when the clock cannot be read.
    pub fn utc_ms(&self) -> Result<i64, StoreError> {
        self.clock.utc_ms().map_err(StoreError::Clock)
    }

    /// The ids of Issues matching `filter`, in its `sort:` order, else most
    /// recently updated first. Archived Issues are left out unless the filter
    /// names `archived`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Filter`] when the filter does not parse, does not fit
    /// the Scheme or names an Issue that does not exist, or any SQLite
    /// failure.
    pub fn find(&self, filter: &str, context: Context<'_>) -> Result<Vec<Uuid>, StoreError> {
        let mut query = parse(filter)?;
        let issues = self.issues_by_id(&mut query)?;
        let lists = self.shortlists_by_id(&mut query)?;
        let projects = self.projects_by_id(&mut query)?;
        // The one earlier in the filter text, as a reader meets it.
        let missing = issues
            .into_iter()
            .chain(lists)
            .chain(projects)
            .min_by_key(|err| match err {
                FilterError::NoIssue { span, .. }
                | FilterError::NoShortlist { span, .. }
                | FilterError::NoProject { span, .. }
                | FilterError::ShortlistNameShared { span, .. } => span.0,
                _ => usize::MAX,
            });
        let resolved = self.schemes.resolve(&query, context)?;
        // After resolving, so a filter that does not fit the Scheme is named first.
        if let Some(missing) = missing {
            return Err(missing.into());
        }
        let holding = self.schemes.holding()?.at(self.utc_ms()?);
        let (sql, params) = query::compile(&resolved, holding);
        let mut stmt = self.conn.prepare(&sql)?;
        let ids = stmt.query_map(rusqlite::params_from_iter(params), |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        ids.map(|id| uuid_from(&id?)).collect()
    }

    /// Rewrites each Issue named in a term whose field takes one as its id,
    /// returning the first name that matches none. An id that children or a
    /// `blocks` Link point at counts, since `tm show` prints it even when a
    /// merge left its Issue out. A Scheme reference field's id is matched as
    /// stored, whether or not its Issue is held.
    fn issues_by_id(&self, query: &mut Query) -> Result<Option<FilterError>, StoreError> {
        let mut missing = None;
        for term in &mut query.terms {
            let Term::Match { field, values, .. } = term else {
                continue;
            };
            let issue_field = takes_issue(&field.0);
            let name = match issue_field {
                Some(issue_field) => issue_field.name().to_owned(),
                None if takes_reference(self.schemes.here(), &field.0) => field.0.clone(),
                None => continue,
            };
            for (value, span) in values {
                let FilterValue::Text(text) = value else {
                    continue;
                };
                let reference = text.trim();
                let found = if let Ok(id) = Uuid::parse_str(reference) {
                    let known = match issue_field {
                        None => true,
                        Some(issue_field) => {
                            self.issue(id)?.is_some()
                                || match issue_field {
                                    IssueField::Parent => !self.children(id)?.is_empty(),
                                    IssueField::BlockedBy | IssueField::Blocking => {
                                        self.blocks_at(id)?
                                    }
                                }
                        }
                    };
                    known.then_some(id)
                } else if tm_core::project::parse_issue_key(&reference.to_ascii_uppercase())
                    .is_some()
                {
                    self.issue_by_key(reference)?
                } else {
                    continue;
                };
                if found.is_none() {
                    missing.get_or_insert(FilterError::NoIssue {
                        field: name.clone(),
                        value: reference.to_owned(),
                        span: *span,
                    });
                }
                *text = found.unwrap_or_else(Uuid::nil).to_string();
            }
        }
        Ok(missing)
    }

    fn blocks_at(&self, id: Uuid) -> Result<bool, StoreError> {
        let (sql, params) = query::holding_at(self.schemes.holding()?, id);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(rusqlite::params_from_iter(params), |row| row.get(0))?)
    }

    /// Rewrites each list a `shortlist:` term names as the ids of the live
    /// lists it names, returning the first that names none or is shared. An
    /// id names its list; a name matches without case in every Project, as
    /// the filter spans them, and one a merge left on two lists in a Project
    /// is refused until one is renamed (ADR 0016).
    fn shortlists_by_id(&self, query: &mut Query) -> Result<Option<FilterError>, StoreError> {
        let mut missing = None;
        for term in &mut query.terms {
            let Term::Match { field, values, .. } = term else {
                continue;
            };
            if !same_field(&field.0, "shortlist") {
                continue;
            }
            let mut ids = Vec::with_capacity(values.len());
            for (value, span) in values.drain(..) {
                let FilterValue::Text(text) = &value else {
                    ids.push((value, span));
                    continue;
                };
                // Left for resolving to refuse as blank.
                if text.trim().is_empty() {
                    ids.push((value, span));
                    continue;
                }
                let value = text.trim().to_owned();
                let found = match shortlist::live_named(&self.conn, &value)? {
                    Ok(found) if found.is_empty() => {
                        missing.get_or_insert(FilterError::NoShortlist { value, span });
                        vec![Uuid::nil()]
                    }
                    Ok(found) => found,
                    Err(count) => {
                        let shared = FilterError::ShortlistNameShared { value, span, count };
                        missing.get_or_insert(shared);
                        vec![Uuid::nil()]
                    }
                };
                ids.extend(
                    found
                        .into_iter()
                        .map(|id| (FilterValue::Text(id.to_string()), span)),
                );
            }
            *values = ids;
        }
        Ok(missing)
    }

    /// Rewrites each Project key a `project:` term names as its Project's id,
    /// and each id in the one spelling the column holds, returning the first
    /// that names none. A key matches without case, and a retired key still
    /// names its Project; anything else is left for resolving to refuse.
    fn projects_by_id(&self, query: &mut Query) -> Result<Option<FilterError>, StoreError> {
        let mut missing = None;
        for term in &mut query.terms {
            let Term::Match { field, values, .. } = term else {
                continue;
            };
            if !same_field(&field.0, "project") {
                continue;
            }
            for (value, span) in values {
                let FilterValue::Text(text) = value else {
                    continue;
                };
                let key = text.trim().to_ascii_uppercase();
                let found = if let Ok(id) = Uuid::parse_str(text.trim()) {
                    let id = ProjectId::from_uuid(id);
                    project::exists(&self.conn, id)?.then_some(id)
                } else if tm_core::project::is_key(&key) {
                    project::key_holder(&self.conn, &key)?
                } else {
                    continue;
                };
                if found.is_none() {
                    missing.get_or_insert(FilterError::NoProject {
                        value: text.trim().to_owned(),
                        span: *span,
                    });
                }
                *text = found
                    .unwrap_or(ProjectId::from_uuid(Uuid::nil()))
                    .to_string();
            }
        }
        Ok(missing)
    }

    /// Refuses ahead of the write, which checks again, a clear of `field` that
    /// would leave `issue` missing a field it holds.
    ///
    /// # Errors
    ///
    /// [`StoreError::MissingFields`], or any SQLite failure.
    pub fn check_unset(&self, issue: Uuid, field: &str) -> Result<(), StoreError> {
        self.read(|store| {
            let scheme = store.schemes.of_issue(&store.conn, issue)?;
            let (_, had) = validate::violations(&store.conn, scheme, issue, None)?;
            let (_, after) = validate::violations(&store.conn, scheme, issue, Some(field))?;
            // A clear never adds an uncarried value.
            let added = violation::added(&had, after);
            refuse_missing(issue, &added)?;
            refuse_outside(&added)
        })
        .map_err(|err| err.named(&self.conn))
    }

    /// Refuses `parent` for `issue` ahead of the write, which checks again.
    ///
    /// # Errors
    ///
    /// As setting it would: itself, a descendant, or a cycle of held Links.
    pub fn check_parent(&self, issue: Uuid, parent: Uuid) -> Result<(), StoreError> {
        validate::parent_allowed(&self.conn, self.schemes.here(), issue, parent)
            .map_err(|err| err.named(&self.conn))
    }

    /// Ahead of a create in `project`, which checks again.
    ///
    /// # Errors
    ///
    /// [`StoreError::ParentType`], or any SQLite failure.
    pub fn check_new_parent_type(
        &self,
        project: ProjectId,
        issue_type: &str,
        parent: Uuid,
    ) -> Result<(), StoreError> {
        let scheme = self.schemes.of_in(&self.conn, project)?;
        family::parent_type_allowed(&self.conn, scheme, (None, issue_type), parent)
            .map_err(|err| err.named(&self.conn))
    }

    /// Ahead of a write, which checks again. `parent` is the parent `issue`
    /// will have, not read from the store; `new_type` also checks the children.
    ///
    /// # Errors
    ///
    /// [`StoreError::ParentType`], or any SQLite failure.
    pub fn check_parent_types(
        &self,
        issue: Uuid,
        new_type: Option<&str>,
        parent: Option<Uuid>,
    ) -> Result<(), StoreError> {
        family::types_allowed(&self.conn, &self.schemes, issue, new_type, parent)
            .map_err(|err| err.named(&self.conn))
    }

    /// An Issue as it currently reads, labelled from the Scheme.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row;
    /// `Ok(None)` when the Issue does not exist.
    pub fn issue(&self, issue_id: Uuid) -> Result<Option<IssueView>, StoreError> {
        Ok(self.issues(&[issue_id])?.pop())
    }

    /// The Issues `ids` names, in that order, read together; an id with no
    /// Issue is left out.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn issues(&self, ids: &[Uuid]) -> Result<Vec<IssueView>, StoreError> {
        self.read(|store| read::issues(&store.conn, &store.schemes, ids))
    }

    /// Every Issue, archived and finished ones included, by id.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn every_issue(&self) -> Result<Vec<IssueView>, StoreError> {
        self.read(|store| {
            let ids = store
                .conn
                .prepare("SELECT id FROM issues ORDER BY id")?
                .query_map([], |row| row.get::<_, Vec<u8>>(0))?
                .map(|id| uuid_from(&id?))
                .collect::<Result<Vec<_>, _>>()?;
            read::issues(&store.conn, &store.schemes, &ids)
        })
    }

    /// The cycle a held Link closes under `scheme`, through `within` alone.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn held_cycle(
        &self,
        scheme: &Scheme,
        (source, link_type, target): (Uuid, &str, Uuid),
        within: &HashSet<Uuid>,
    ) -> Result<Option<Vec<Uuid>>, StoreError> {
        self.read(|store| {
            validate::held_cycle(&store.conn, scheme, (source, link_type, target), within)
        })
    }

    /// The Links `issue` holds at either end, by type, outward before
    /// inward.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownIssue`], any SQLite failure, or
    /// [`StoreError::Corrupt`] for a malformed row.
    pub fn links(&self, issue: Uuid) -> Result<Vec<LinkView>, StoreError> {
        self.read(|store| {
            apply::issue_project(&store.conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
            read::links(&store.conn, store.schemes.here(), issue)
        })
    }

    /// The comments on `issue`, oldest first.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownIssue`], any SQLite failure, or
    /// [`StoreError::Corrupt`] for a malformed row.
    pub fn comments(&self, issue: Uuid) -> Result<Vec<CommentView>, StoreError> {
        self.read(|store| {
            apply::issue_project(&store.conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
            read::comments(&store.conn, issue)
        })
    }

    /// `issue`'s Checks, in the order they were added, without removed ones.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownIssue`], or any SQLite failure.
    pub fn checks(&self, issue: Uuid) -> Result<Vec<CheckView>, StoreError> {
        self.read(|store| {
            apply::issue_project(&store.conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
            read::checks(&store.conn, issue)
        })
    }

    /// `issue`'s Gates not lifted, each judged against this Replica's clock.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownIssue`], or any SQLite failure.
    pub fn gates(&self, issue: Uuid) -> Result<Vec<GateView>, StoreError> {
        let now_ms = self.utc_ms()?;
        self.read(|store| {
            apply::issue_project(&store.conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
            read::gates(&store.conn, issue, now_ms)
        })
    }

    /// Runs `reads` in one read transaction, so what they return never mixes
    /// two writers' commits. Nested calls share the outer transaction.
    ///
    /// # Errors
    ///
    /// What `reads` returns, or any SQLite failure starting the transaction.
    pub fn read<T, E: From<StoreError>>(
        &self,
        reads: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        let _tx = if self.conn.is_autocommit() {
            Some(
                self.conn
                    .unchecked_transaction()
                    .map_err(StoreError::from)?,
            )
        } else {
            None
        };
        reads(self)
    }

    /// Logged operations the last rebuild could not apply, in log order.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn unapplied(&self) -> Result<Vec<Unapplied>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq, op_id, reason FROM unapplied ORDER BY seq")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (seq, op_id, reason) = row?;
            Ok(Unapplied {
                seq,
                op_id: uuid_from(&op_id)?,
                reason,
            })
        })
        .collect()
    }

    /// Drops the projection tables and replays the whole log into fresh ones,
    /// in one transaction, stamping `PROJECTION_VERSION` last. Each operation's
    /// stored hash is checked against its content before it is applied; one
    /// whose content does not fit, or a create whose Key cannot be recorded,
    /// is recorded and counted, see [`Store::unapplied`].
    ///
    /// # Errors
    ///
    /// [`StoreError::Replay`] naming the first operation that cannot be read
    /// or fails its hash, which leaves the previous projections in place, or
    /// [`StoreError::Busy`].
    pub fn rebuild(&mut self) -> Result<usize, StoreError> {
        self.last_write = None;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let unapplied = rebuild_in(&tx)?;
        tx.commit()?;
        Ok(unapplied)
    }
}

/// The session `draft`'s operation records: none for an import, which records
/// where it came from rather than who ran it. A source operation is refused
/// without a source.
fn written_in(draft: &Draft, source: Option<&str>) -> Result<Option<String>, StoreError> {
    if source.is_none() && draft.change.source_only() {
        return Err(StoreError::Invalid {
            field: "source".into(),
            reason: "a source operation is written only by an import".into(),
            valid: Vec::new(),
        });
    }
    Ok(source
        .is_none()
        .then(|| draft.actor.session().map(str::to_owned))
        .flatten())
}

/// [`Store::rebuild`] inside a transaction the caller commits.
fn rebuild_in(tx: &Transaction<'_>) -> Result<usize, StoreError> {
    let _rebuild = tracing::info_span!("rebuild").entered();
    tx.execute_batch(schema::DROP_PROJECTIONS)?;
    tx.execute_batch(schema::PROJECTIONS)?;
    let rows = log::in_replay_order(tx)?;
    let mut unapplied = 0;
    for row in &rows {
        if !replay(tx, row)? {
            unapplied += 1;
        }
    }
    unapplied += record_dangling_links(tx)?;
    tracing::info!(ops = rows.len(), unapplied, "replayed");
    tx.execute_batch(schema::TEXT_INDEX)?;
    tx.execute_batch(&format!(
        "PRAGMA user_version = {}",
        schema::PROJECTION_VERSION
    ))?;
    Ok(unapplied)
}

/// Imported drafts as a write takes them, once each may be imported.
pub(crate) fn imported(
    drafts: Vec<(Draft, Provenance)>,
) -> Result<Vec<(Draft, Option<Provenance>)>, StoreError> {
    for (draft, provenance) in &drafts {
        validate::check_importable(&draft.change)?;
        check_wall(provenance.at).map_err(|reason| StoreError::Invalid {
            field: "time".into(),
            reason,
            valid: Vec::new(),
        })?;
    }
    Ok(drafts
        .into_iter()
        .map(|(draft, provenance)| (draft, Some(provenance)))
        .collect())
}

/// The one Issue a write judged from a version or a Claim writes, which
/// those checks are made against.
fn judged(drafts: &[(Draft, Option<Provenance>)]) -> Result<Uuid, StoreError> {
    let subjects: BTreeSet<Uuid> = drafts.iter().map(|(draft, _)| draft.subject).collect();
    match Vec::from_iter(subjects)[..] {
        [issue] => Ok(issue),
        ref subjects => Err(StoreError::Invalid {
            field: "a write judged from a version or a Claim".into(),
            reason: format!("must write one Issue, not {}", subjects.len()),
            valid: Vec::new(),
        }),
    }
}

/// A wall time's milliseconds, if an operation can hold it.
fn check_wall(wall: WallTime) -> Result<u64, String> {
    let ms = u64::try_from(wall.utc_ms)
        .ok()
        .filter(|ms| *ms <= MAX_MS)
        .ok_or_else(|| format!("{} ms is outside the supported range", wall.utc_ms))?;
    if wall.offset_min.unsigned_abs() > MAX_OFFSET_MIN {
        return Err(format!(
            "UTC offset of {} minutes is not a real offset",
            wall.offset_min
        ));
    }
    Ok(ms)
}

/// Checks, stamps, logs and applies `drafts` inside `tx`, after the clock's
/// `hlc`; returns the operations and the clock after them. An imported draft
/// keeps its source and its time there; its clock is still now.
fn write_drafts(
    tx: &Transaction<'_>,
    schemes: &Schemes,
    drafts: Vec<(Draft, Option<Provenance>)>,
    ((now, now_ms), undoing): ((WallTime, u64), bool),
    mut hlc: Hlc,
) -> Result<(Vec<Op>, Hlc), StoreError> {
    let replica: Vec<u8> =
        tx.query_row("SELECT v FROM meta WHERE k = 'replica_id'", [], |row| {
            row.get(0)
        })?;
    let replica_id = uuid_from(&replica)?;
    // An undo restores a state, and an import records one reached elsewhere,
    // so neither is held to what a Status requires.
    let recorded = undoing || drafts.iter().any(|(_, provenance)| provenance.is_some());
    let mut ops: Vec<Op> = Vec::with_capacity(drafts.len());
    // Each Issue's state before the batch is the bar it is held to after:
    // a batch may not make it worse, but an Issue that arrived incomplete
    // or inconsistent stays editable.
    let mut before = BTreeMap::new();
    let mut written: BTreeMap<Uuid, BTreeSet<String>> = BTreeMap::new();
    let mut family = family::Family::default();
    let mut half_held = BTreeSet::new();
    let mut was_finished = BTreeSet::new();
    let mut pending: VecDeque<_> = snooze::last(drafts).into();
    let mut cleared = false;
    loop {
        let Some((draft, provenance)) = pending.pop_front() else {
            // Whatever finished an Issue or deleted its list, membership
            // clears in the same batch (ADR 0016), once.
            if cleared {
                break;
            }
            cleared = true;
            pending.extend(shortlist::clearing(tx, schemes, &ops, &was_finished)?);
            pending.extend(snooze::clearing(tx, schemes, &ops)?);
            continue;
        };
        let scheme = schemes.of_in(tx, draft.project)?;
        if let Entry::Vacant(entry) = before.entry(draft.subject) {
            entry.insert(validate::violations(tx, scheme, draft.subject, None)?.1);
            if shortlist::half_held(tx, draft.subject)? {
                half_held.insert(draft.subject);
            }
            if shortlist::finished(tx, scheme, draft.subject)? {
                was_finished.insert(draft.subject);
            }
        }
        let (source, at) = provenance.map_or((None, now), |p| (Some(p.source), p.at));
        let session = written_in(&draft, source.as_deref())?;
        let writing = validate::Writing {
            actor: &draft.actor,
            project: draft.project,
            at_ms: at.utc_ms,
            undoing,
            imported: source.is_some(),
        };
        let change = validate::check(tx, scheme, &writing, draft.subject, draft.change)?;
        family.note(draft.subject, &change, &writing);
        if let Some(field) = valued(&change) {
            written.entry(draft.subject).or_default().insert(field);
        }
        hlc = hlc.tick(now_ms);
        let op = Op {
            v: CURRENT_VERSION,
            op_id: Uuid::now_v7(),
            replica_id,
            actor: draft.actor.name().to_owned(),
            on_behalf_of: draft.actor.on_behalf_of().map(str::to_owned),
            source,
            project: draft.project,
            subject: draft.subject,
            kind: change.kind().to_owned(),
            hlc,
            base_seq: base_seq(tx, draft.project)?,
            utc_ms: at.utc_ms,
            offset_min: at.offset_min,
            payload: serde_json::to_string(&change).map_err(OpError::from)?,
            session,
        };
        op.change()?;
        // Inside the write transaction, so concurrent creates never share a Key.
        let assigned_key = match change {
            Change::Create => Some(project::next_key(tx, op.project)?),
            _ => None,
        };
        log::insert(tx, &op, &change, assigned_key.as_deref())?;
        let batch = ops.first().map_or(op.op_id, |first| first.op_id);
        tx.execute(
            "INSERT INTO op_batches (op_id, batch) VALUES (?1, ?2)",
            [op.op_id.as_bytes(), batch.as_bytes()],
        )?;
        let effects = apply::Effects {
            assigned_key: assigned_key.as_deref(),
            ..apply::Effects::default()
        };
        if let Some(reason) = apply(tx, &op, effects)? {
            return Err(StoreError::Corrupt(format!(
                "a write this store checked did not apply in full: {reason}"
            )));
        }
        if let Some(key) = &assigned_key {
            project::count_key(tx, key, op.project, op.op_id)?;
        }
        ops.push(op);
    }
    no_worse(tx, schemes, before, (&written, undoing, recorded))?;
    family.allowed(tx, schemes)?;
    shortlist::check_batch(tx, &ops, &half_held)?;
    memory::check_batch(tx, &ops)?;
    Ok((ops, hlc))
}

/// The change a logged `payload` holds. One that names a kind this tm cannot
/// read is taken for a newer tm's; only replay and restore check its hash.
/// `what` names it when it is damaged.
pub(crate) fn logged(what: &str, payload: &str) -> Result<Change, StoreError> {
    Change::read(payload).map_err(|err| match err {
        OpError::Payload(_) => StoreError::Corrupt(format!("{what} cannot be read")),
        err => err.into(),
    })
}

/// The latest server position in `project`'s log.
fn base_seq(tx: &Transaction<'_>, project: ProjectId) -> Result<u64, StoreError> {
    let seq: i64 = tx.query_row(
        "SELECT coalesce(max(server_seq), 0) FROM ops WHERE project = ?1",
        [project.to_string()],
        |row| row.get(0),
    )?;
    rust_int(seq)
}

/// The field `change` gives a value or an element, if any.
fn valued(change: &Change) -> Option<String> {
    match change {
        Change::SetField { field, value, .. } if !value.is_null() => Some(field.clone()),
        Change::Add { field, .. } => Some(field.clone()),
        _ => None,
    }
}

/// Refuses a batch that gave an Issue a Violation it did not have, or wrote a
/// value for a field its type does not carry.
fn no_worse(
    tx: &Transaction<'_>,
    schemes: &Schemes,
    before: BTreeMap<Uuid, Vec<Violation>>,
    (written, undoing, recorded): (&BTreeMap<Uuid, BTreeSet<String>>, bool, bool),
) -> Result<(), StoreError> {
    let none = BTreeSet::new();
    for (issue, had) in before {
        let scheme = schemes.of_issue(tx, issue)?;
        let wrote = written.get(&issue).unwrap_or(&none);
        let (issue_type, after) = validate::violations(tx, scheme, issue, None)?;
        let refused: Vec<Violation> = after
            .into_iter()
            .filter(|violation| {
                !violation::had(&had, violation)
                    || matches!(violation, Violation::UncarriedField { field } if wrote.contains(field))
            })
            .filter(|violation| !(recorded && violation.unmet().is_some()))
            .collect();
        refuse_missing(issue, &refused)?;
        let uncarried: Vec<&String> = refused
            .iter()
            .filter_map(|violation| match violation {
                Violation::UncarriedField { field } => Some(field),
                Violation::MissingField { .. }
                | Violation::MissingForStatus { .. }
                | Violation::UnfilledTemplate { .. }
                | Violation::StatusOutsideWorkflow
                // `family` refuses it, naming the pair and what is allowed.
                | Violation::ParentType { .. } => None,
            })
            .collect();
        if !uncarried.is_empty() {
            return Err(uncarried_refusal(
                scheme,
                &issue_type.unwrap_or_default(),
                &uncarried,
                (wrote, undoing),
            ));
        }
        refuse_outside(&refused)?;
    }
    Ok(())
}

/// Refuses every missing field `added` names: those the Scheme requires, then
/// those the Status requires, with it as the target when there are any.
fn refuse_missing(issue: Uuid, added: &[Violation]) -> Result<(), StoreError> {
    let required = added.iter().filter_map(|violation| match violation {
        Violation::MissingField { field } => Some(field.as_str()),
        _ => None,
    });
    let for_status = || added.iter().filter_map(Violation::unmet);
    let fields: Vec<String> = required
        .chain(for_status().map(|(_, field)| field))
        .map(str::to_owned)
        .collect();
    if fields.is_empty() {
        return Ok(());
    }
    Err(StoreError::MissingFields {
        issue: issue.into(),
        fields,
        target: for_status().next().map(|(status, _)| status.to_owned()),
    })
}

/// Refuses a Status `added` says is outside the type's Workflow.
fn refuse_outside(added: &[Violation]) -> Result<(), StoreError> {
    if added.contains(&Violation::StatusOutsideWorkflow) {
        return Err(StoreError::Invalid {
            field: "status".into(),
            reason: "is not in the Workflow of the Issue's type".into(),
            valid: Vec::new(),
        });
    }
    Ok(())
}

/// The refusal of values held for `uncarried`, fields `issue_type` does not
/// carry: one the batch wrote by itself, else every one it left behind.
fn uncarried_refusal(
    scheme: &Scheme,
    issue_type: &str,
    uncarried: &[&String],
    (wrote, undoing): (&BTreeSet<String>, bool),
) -> StoreError {
    let valid = scheme
        .fields
        .iter()
        .filter(|def| !def.derived && scheme.carries(issue_type, def))
        .map(|def| def.name.clone())
        .collect();
    if let Some(field) = uncarried.iter().find(|field| wrote.contains(**field)) {
        return StoreError::Invalid {
            field: (*field).clone(),
            reason: format!("is not a field of type {issue_type}"),
            valid,
        };
    }
    let (field, rest) = (uncarried[0], &uncarried[1..]);
    let named = if undoing {
        format!("type {issue_type}, which this undo restores,")
    } else {
        format!("type {issue_type}")
    };
    let (held, carry, clear) = match rest {
        [] => ("holds a value".to_owned(), "does not carry it", "it"),
        [other] => (
            format!("holds a value, as does {other}"),
            "carries none of them",
            "them",
        ),
        [others @ .., last] => {
            let others: Vec<&str> = others.iter().map(|name| name.as_str()).collect();
            let held = format!("holds a value, as do {} and {last}", others.join(", "));
            (held, "carries none of them", "them")
        }
    };
    let clear = if undoing {
        String::new()
    } else {
        format!("; clear {clear} in the same change")
    };
    StoreError::Invalid {
        field: field.clone(),
        reason: format!("{held}, and {named} {carry}{clear}"),
        valid,
    }
}

/// The clock's last value. The log bounds it as well as `last_hlc`, so a lost
/// or stale clock state never moves it back past this Replica's own writes.
fn last_hlc(tx: &Transaction<'_>) -> Result<Hlc, StoreError> {
    let last: i64 = tx.query_row(
        "SELECT max(
           coalesce((SELECT v FROM meta WHERE k = 'last_hlc'), 0),
           coalesce((SELECT max(hlc) FROM ops
                     WHERE replica_id = (SELECT v FROM meta WHERE k = 'replica_id')), 0))",
        [],
        |row| row.get(0),
    )?;
    Ok(Hlc::from_raw(rust_int(last)?))
}

/// Replay keeps a Link whose target has not replayed, since it may be in a
/// later chain; once every chain has, one still missing is recorded against
/// the operation that added the Link.
fn record_dangling_links(tx: &Transaction<'_>) -> Result<usize, StoreError> {
    let dangling = {
        let mut stmt = tx
            .prepare("SELECT type, src, dst FROM links WHERE dst NOT IN (SELECT id FROM issues)")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (link_type, src, dst) in &dangling {
        let target = uuid_from(dst)?;
        let (seq, op_id): (i64, Vec<u8>) = tx.query_row(
            "SELECT o.seq, o.op_id FROM field_versions v JOIN ops o ON o.op_id = v.op_id
             WHERE v.issue_id = ?1 AND v.field = ?2 AND v.elem = ?3",
            params![
                src,
                tm_core::link::FIELD,
                tm_core::link::elem(link_type, target)
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        tx.execute(
            "INSERT INTO unapplied (seq, op_id, reason) VALUES (?1, ?2, ?3)",
            params![
                seq,
                op_id,
                format!("applied, but the Issue {target} it links to does not exist")
            ],
        )?;
    }
    Ok(dangling.len())
}

/// A `set_field` whose labels the Scheme check fills in.
fn set(field: &str, value: serde_json::Value) -> Change {
    Change::SetField {
        field: field.to_owned(),
        label: String::new(),
        value,
        value_label: None,
    }
}

/// Applies one logged operation, returning whether it fit; one that does not
/// is recorded in `unapplied` rather than stopping the rebuild.
fn replay(tx: &Transaction<'_>, row: &log::StoredOp) -> Result<bool, StoreError> {
    let wrap = |source: StoreError| StoreError::Replay {
        seq: row.seq,
        op_id: Uuid::from_slice(&row.op_id).ok(),
        source: Box::new(source),
    };
    let (op, server_seq, received) = row.decode().map_err(wrap)?;
    if op.op_hash().as_slice() != row.op_hash.as_slice() {
        return Err(wrap(StoreError::Corrupt(
            "its stored hash does not match its content".into(),
        )));
    }
    let sql = |result: rusqlite::Result<usize>| result.map_err(|err| wrap(err.into()));
    sql(tx.execute("SAVEPOINT replay_op", []))?;
    let effects = apply::Effects {
        server_seq,
        server_received_ms: received,
        assigned_key: row.assigned_key.as_deref(),
    };
    let applied = match apply(tx, &op, effects) {
        Ok(None) => {
            sql(tx.execute("RELEASE replay_op", []))?;
            true
        }
        Ok(Some(reason)) => {
            tracing::debug!(seq = row.seq, %reason, "set aside");
            sql(tx.execute("RELEASE replay_op", []))?;
            sql(tx.execute(
                "INSERT INTO unapplied (seq, op_id, reason) VALUES (?1, ?2, ?3)",
                params![row.seq, op.op_id.as_bytes(), reason],
            ))?;
            false
        }
        Err(
            err @ (StoreError::UnknownIssue(_)
            | StoreError::DuplicateIssue(_)
            | StoreError::UnknownProject(_)
            | StoreError::DuplicateProject(_)
            | StoreError::KeyTaken { .. }
            | StoreError::ProjectMismatch { .. }
            | StoreError::SubjectNotProject { .. }
            | StoreError::UnknownShortlist(_)
            | StoreError::DuplicateShortlist(_)
            | StoreError::ShortlistMismatch { .. }
            | StoreError::UnknownMemory(_)
            | StoreError::DuplicateMemory(_)
            | StoreError::MemoryMismatch { .. }
            | StoreError::UnknownFinding(_)
            | StoreError::DuplicateFinding(_)
            | StoreError::FindingMismatch { .. }
            | StoreError::Invalid { .. }),
        ) => {
            tracing::debug!(seq = row.seq, reason = %err, "set aside");
            sql(tx.execute("ROLLBACK TO replay_op", []))?;
            sql(tx.execute("RELEASE replay_op", []))?;
            sql(tx.execute(
                "INSERT INTO unapplied (seq, op_id, reason) VALUES (?1, ?2, ?3)",
                params![row.seq, op.op_id.as_bytes(), err.to_string()],
            ))?;
            false
        }
        Err(err) => return Err(wrap(err)),
    };
    if let Some(key) = row.assigned_key.as_deref() {
        project::count_key(tx, key, op.project, op.op_id).map_err(wrap)?;
    }
    Ok(applied)
}
