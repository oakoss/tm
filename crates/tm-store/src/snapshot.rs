//! The read-only Snapshot: a copy of the store published after writes, for
//! readers that cannot write any file, such as a sandboxed Agent (ADR 0001).

use std::fmt::Write as _;
use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use tm_core::Scheme;
use uuid::Uuid;

use crate::{Store, StoreError, SystemClock, schema};

/// Held while a Snapshot is copied and renamed, so publishes land in the
/// order their writes did and a slow one never replaces a newer copy.
const LOCK: &str = "snapshot.lock";

/// The prefix of a Snapshot being copied; one left behind was interrupted.
const PARTIAL: &str = ".snapshot-";

impl Store {
    /// Opens the Snapshot at `path` of Workspace `workspace`, read-only and
    /// immutable: SQLite takes no lock and creates no file, so a reader that
    /// can write nothing opens it. Nothing is set up or rebuilt, so a
    /// Snapshot this build cannot read as it is is refused.
    ///
    /// # Errors
    ///
    /// As [`Store::open_existing`] for a file that is not this Workspace's
    /// store, or [`StoreError::SnapshotVersion`] when it was published by a
    /// build with other projections.
    pub fn open_snapshot(path: &Path, workspace: Uuid) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(
            format!("{}?immutable=1", uri(path)),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Self::check(&conn, path, workspace)?;
        let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if found != schema::PROJECTION_VERSION {
            return Err(StoreError::SnapshotVersion {
                found,
                expected: schema::PROJECTION_VERSION,
            });
        }
        // A large sort can spill to a temporary file, which a sandbox that
        // denies every write refuses.
        conn.execute_batch("PRAGMA temp_store = MEMORY")?;
        Self::collate(&conn)?;
        let store = Self {
            conn,
            clock: Box::new(SystemClock),
            schemes: crate::Schemes::one(Scheme::built_in()),
            opened: false,
            last_write: None,
            appended: 0,
            place: crate::Workplace::default(),
        };
        // A Snapshot is read-only, so an older log is refused, not upgraded;
        // the `PROJECTION_VERSION` check refuses one from before.
        if crate::log::columns(&store.conn)? != crate::log::COLUMNS {
            return Err(StoreError::FormatChanged);
        }
        Ok(store)
    }

    /// Publishes this store as the Snapshot at `path`: copied beside it, then
    /// renamed over it, so a reader finds the old copy or the new one, never
    /// part of either. Then checkpoints the log, a natural point to make
    /// recent writes durable.
    ///
    /// # Errors
    ///
    /// [`StoreError::Snapshot`] when the lock or the rename fails, or any SQLite
    /// failure copying the store.
    pub fn publish_snapshot(&self, path: &Path) -> Result<(), StoreError> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let failed = |path: &Path| {
            let path = path.to_path_buf();
            move |source| StoreError::Snapshot { path, source }
        };
        let lock_path = dir.join(LOCK);
        let lock = File::create(&lock_path).map_err(failed(&lock_path))?;
        lock.lock().map_err(failed(&lock_path))?;
        remove_partial(dir);
        let partial = dir.join(format!("{PARTIAL}{}.db", Uuid::now_v7()));
        let cloned = clone(&self.conn, &partial).unwrap_or_else(|err| {
            tracing::debug!(%err, "the store was not cloned");
            false
        });
        let copied = if cloned {
            Ok(())
        } else {
            remove_partial(dir);
            copy(&self.conn, &partial)
        };
        let copied = copied
            .map_err(StoreError::from)
            .and_then(|()| fs::rename(&partial, path).map_err(failed(path)));
        if copied.is_err() {
            let _ = fs::remove_file(&partial);
        }
        drop(lock);
        copied?;
        // PASSIVE waits for no reader, so a write never stalls on one; the
        // log can then outgrow what one checkpoint copies, until a later one.
        self.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))?;
        Ok(())
    }
}

/// Clones the store's file to `to` on macOS, where APFS shares its blocks, so
/// the cost does not grow with the store; false when [`copy`] must do it. On
/// a volume that cannot clone, `cp` copies the file.
///
/// The file alone is the whole store only once every WAL frame is in it, and
/// a reader on an older version keeps frames out. The write lock held here
/// keeps new ones from landing, and a second connection checkpoints, which
/// one in a transaction cannot.
fn clone(store: &Connection, to: &Path) -> rusqlite::Result<bool> {
    let from = store.path().filter(|_| cfg!(target_os = "macos"));
    let Some(from) = from.filter(|path| !path.is_empty()) else {
        return Ok(false);
    };
    let locked = Transaction::new_unchecked(store, TransactionBehavior::Immediate)?;
    let checkpointer = Connection::open_with_flags(
        from,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    checkpointer.execute_batch("PRAGMA synchronous = NORMAL")?;
    let whole = checkpointer.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
        let (busy, frames, copied): (i64, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        Ok(busy == 0 && frames >= 0 && frames == copied)
    })?;
    // Another process reads the file: closing a descriptor on it in this one
    // would drop the locks SQLite holds.
    let cloned = whole
        && Command::new("/bin/cp")
            .arg("-c")
            .args([Path::new(from), to])
            .output()
            .is_ok_and(|out| out.status.success());
    drop(locked);
    if cloned {
        leave_wal(&Connection::open(to)?)?;
    }
    Ok(cloned)
}

fn copy(store: &Connection, to: &Path) -> rusqlite::Result<()> {
    let mut copy = Connection::open(to)?;
    Backup::new(store, &mut copy)?.run_to_completion(i32::MAX, Duration::ZERO, None)?;
    leave_wal(&copy)
}

/// A copy keeps the store's WAL mark, which a reader denied every write
/// cannot open without `immutable=1`, so it is switched back.
fn leave_wal(copy: &Connection) -> rusqlite::Result<()> {
    copy.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))
}

/// Removes copies an interrupted publish left; the lock is held, so none is
/// live.
fn remove_partial(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(PARTIAL))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Percent-encoded so `?`, `#` and non-UTF-8 bytes survive; the empty
/// authority keeps a path starting `//` from reading as a host.
pub(crate) fn uri(path: &Path) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(*byte));
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_encodes_what_a_uri_would_read_as_syntax() {
        assert_eq!(
            uri(Path::new("/a b/c?d#e%f/ü.db")),
            "file:///a%20b/c%3Fd%23e%25f/%C3%BC.db"
        );
        assert_eq!(uri(Path::new("//host/x")), "file:////host/x");
        assert!(uri(Path::new("rel/x.db")).starts_with("file:///"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_store_is_cloned_only_with_every_write_in_its_file() {
        let dir = std::env::temp_dir().join(format!("tm-clone-{}", Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        let store = Connection::open(dir.join("store.db")).unwrap();
        store
            .execute_batch(
                "PRAGMA journal_mode = WAL; CREATE TABLE t (n); INSERT INTO t VALUES (1)",
            )
            .unwrap();
        let count = |conn: &Connection| -> i64 {
            conn.query_row("SELECT count(*) FROM t", [], |row| row.get(0))
                .unwrap()
        };
        let to = dir.join("whole.db");
        assert!(clone(&store, &to).unwrap());
        assert_eq!(count(&Connection::open(&to).unwrap()), 1);
        assert_eq!(fs::read(&to).unwrap()[18..20], [1, 1], "no WAL mark");

        let reader = Connection::open(dir.join("store.db")).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        assert_eq!(count(&reader), 1);
        store.execute_batch("INSERT INTO t VALUES (2)").unwrap();
        let to = dir.join("held-back.db");
        assert!(!clone(&store, &to).unwrap(), "a reader holds frames back");
        assert!(!to.exists());
        reader.execute_batch("COMMIT").unwrap();
        assert!(clone(&store, &to).unwrap());
        assert_eq!(count(&Connection::open(&to).unwrap()), 2);

        reader.execute_batch("BEGIN IMMEDIATE").unwrap();
        store.busy_timeout(Duration::ZERO).unwrap();
        let busy = clone(&store, &dir.join("writing.db")).unwrap_err();
        assert_eq!(
            busy.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy),
            "no clone while another connection writes"
        );
        reader.execute_batch("ROLLBACK").unwrap();

        assert!(!clone(&store, &dir.join("missing/to.db")).unwrap());
        store.execute_batch("INSERT INTO t VALUES (3)").unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
