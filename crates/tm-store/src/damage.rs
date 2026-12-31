//! Damage to a store: logged operations their hash does not vouch for or that
//! are gone, and faults in the database file itself.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use uuid::Uuid;

use crate::export::{check_op, op_record};
use crate::{BUSY_TIMEOUT, Store, StoreError, snapshot};

/// A logged operation a restore would refuse, or a gap where one was. The log
/// is the source of truth (ADR 0005), so nothing here can say what it held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damaged {
    /// Its position in this Replica's log, or that of a gap's first.
    pub seq: i64,
    /// `None`, as for the other fields, when the damage reaches it.
    pub op_id: Option<Uuid>,
    /// What it was written on: an Issue, or a Project, list or memory.
    pub subject: Option<Uuid>,
    pub kind: Option<String>,
    pub utc_ms: Option<i64>,
    pub reason: String,
}

/// What reading a store file found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inspection {
    pub damaged: Vec<Damaged>,
    /// What is wrong with the database file, one fault an entry.
    pub faults: Vec<String>,
    /// The id of every operation read, damaged or not, where it could be read.
    pub ops: HashSet<Uuid>,
    /// How many operations were read whose id could not be.
    pub unnamed: usize,
    /// Whether the log was read to its end, damaged operations and all.
    pub read_whole: bool,
}

impl Inspection {
    #[must_use]
    pub fn is_sound(&self) -> bool {
        self.damaged.is_empty() && self.faults.is_empty()
    }

    /// Whether the whole log was read, with nothing damaged or missing.
    #[must_use]
    pub fn log_is_sound(&self) -> bool {
        self.read_whole && self.damaged.is_empty()
    }
}

/// Reads the store file at `path` for damage, without opening it as a store,
/// which one damaged enough refuses; `immutable` for a Snapshot.
///
/// # Errors
///
/// Any failure [`StoreError::is_damage`] does not call damage, such as a full
/// disk or a lock another process holds: it says nothing of the store.
pub fn inspect(path: &Path, immutable: bool) -> Result<Inspection, StoreError> {
    let mut found = Inspection::default();
    let read = open(path, immutable).and_then(|conn| {
        // One read of the store throughout, or a write between two of them
        // would look like a lost record.
        conn.execute_batch("BEGIN")?;
        found.faults = match faults(&conn) {
            Ok(faults) => faults,
            Err(err) => vec![damage(err)?],
        };
        read_log(&conn, &mut found)
    });
    if let Err(err) = read {
        let fault = damage(err)?;
        if !found.faults.contains(&fault) {
            found.faults.push(fault);
        }
    }
    Ok(found)
}

/// What to call `err` as a fault of the file, when it is one.
fn damage(err: StoreError) -> Result<String, StoreError> {
    if err.is_damage() {
        Ok(err.to_string())
    } else {
        Err(err)
    }
}

fn open(path: &Path, immutable: bool) -> Result<Connection, StoreError> {
    let query = if immutable { "?immutable=1" } else { "" };
    let conn = Connection::open_with_flags(
        format!("{}{query}", snapshot::uri(path)),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Store::collate(&conn)?;
    Ok(conn)
}

fn faults(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    // One row can hold several faults under a `*** in database main ***`.
    Ok(rows
        .iter()
        .flat_map(|row| row.lines())
        .filter(|line| *line != "ok" && !line.starts_with("***"))
        .map(str::to_owned)
        .collect())
}

/// The first damaged operation of `store`'s log, for a writer of exports.
pub(crate) fn first(store: &Store) -> Result<Option<Damaged>, StoreError> {
    let mut found = Inspection::default();
    read_log(&store.conn, &mut found)?;
    Ok(found.damaged.into_iter().next())
}

/// Reads the log into `found`: each operation held to what `tm import` holds
/// an export's to, and the gaps where one is missing.
fn read_log(conn: &Connection, found: &mut Inspection) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT op_id, op_hash, v, kind, replica_id, actor, on_behalf_of, source,
                project, issue_id, field, elem, hlc, base_seq, utc_ms, offset_min,
                payload, server_seq, server_received_ms, assigned_key, session, seq
         FROM ops NOT INDEXED
         ORDER BY seq",
    )?;
    let mut rows = stmt.query([])?;
    let mut seen = HashSet::new();
    let mut positions: Vec<i64> = Vec::new();
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(21)?;
        positions.push(seq);
        let id = |column| {
            let bytes = row.get::<_, Vec<u8>>(column).ok()?;
            Uuid::from_slice(&bytes).ok()
        };
        match id(0) {
            Some(id) => _ = found.ops.insert(id),
            None => found.unnamed += 1,
        }
        let checked = op_record(row).and_then(|record| check_op(0, &record, &mut seen));
        let reason = match checked {
            // A newer tm's operation is whole, only unknown here.
            Ok(()) | Err(StoreError::NewerOperation { .. }) => continue,
            Err(StoreError::InvalidExport { reason, .. } | StoreError::Corrupt(reason)) => reason,
            Err(err) => err.to_string(),
        };
        found.damaged.push(Damaged {
            seq,
            op_id: id(0),
            subject: id(9),
            kind: row.get(3).ok(),
            utc_ms: row.get(14).ok(),
            reason,
        });
    }
    // The log is append-only and numbered from 1, so a gap is a loss. A damaged
    // page can hand its rows over in any order.
    positions.sort_unstable();
    let mut next: i64 = 1;
    for seq in positions {
        if seq > next {
            found.damaged.push(missing(next, seq.saturating_sub(next)));
        }
        next = next.max(seq.saturating_add(1));
    }
    found.damaged.sort_by_key(|damaged| damaged.seq);
    found.read_whole = true;
    Ok(())
}

fn missing(from: i64, count: i64) -> Damaged {
    let reason = if count == 1 {
        format!("the log has no operation {from}")
    } else {
        let to = from.saturating_add(count).saturating_sub(1);
        format!("the log has no operations {from} to {to}")
    };
    Damaged {
        seq: from,
        op_id: None,
        subject: None,
        kind: None,
        utc_ms: None,
        reason,
    }
}
