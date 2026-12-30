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

/// How long a clone waits for another writer before the publish copies the
/// pages instead, which needs no write lock.
const LOCK_WAIT: Duration = Duration::from_millis(50);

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
    /// failure copying the store. A failed checkpoint is only traced: the
    /// Snapshot is in place, and the log keeps the writes for the next one.
    pub fn publish_snapshot(&self, path: &Path) -> Result<(), StoreError> {
        self.publish_with(path, cp)
    }

    fn publish_with(
        &self,
        path: &Path,
        cp: impl FnOnce(&Path, &Path) -> Result<(), NotCloned>,
    ) -> Result<(), StoreError> {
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
        let copied = clone(&self.conn, &partial, cp).or_else(|why| {
            tracing::debug!(%why, "the store was not cloned");
            remove_partial(dir);
            copy(&self.conn, &partial)
        });
        let copied = copied
            .map_err(StoreError::from)
            .and_then(|()| fs::rename(&partial, path).map_err(failed(path)));
        if copied.is_err() {
            let _ = fs::remove_file(&partial);
        }
        copied?;
        // PASSIVE waits for no reader, so a write never stalls on one; the
        // log can then outgrow what one checkpoint copies, until a later one.
        // The lock outlasts it, or it would keep the next publish's own
        // checkpoint, and so its clone, from running.
        let checkpointed = self
            .conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        if let Err(err) = checkpointed {
            tracing::debug!(%err, "the log was not checkpointed");
        }
        drop(lock);
        Ok(())
    }
}

/// Why the store was not cloned, for the trace.
type NotCloned = Box<dyn std::error::Error>;

/// Clones the store's file to `to` with `cp` on macOS, where APFS shares its
/// blocks, so the cost does not grow with the store. On an error `to` may hold
/// part of a file, and [`copy`] must make the Snapshot.
///
/// The file alone is the whole store only once every WAL frame is in it, which
/// a reader on an older version or a checkpoint elsewhere prevents. The write
/// lock is taken before the checkpoint and held until `cp` is done, so no
/// frame lands in between; a second connection holds it, since one in a
/// transaction cannot checkpoint.
fn clone(
    store: &Connection,
    to: &Path,
    cp: impl FnOnce(&Path, &Path) -> Result<(), NotCloned>,
) -> Result<(), NotCloned> {
    if !cfg!(target_os = "macos") {
        return Err("only macOS clones it".into());
    }
    let from = store.path().filter(|path| !path.is_empty());
    let from = Path::new(from.ok_or("its path is not UTF-8")?);
    let second = Connection::open_with_flags(
        from,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    second.busy_timeout(LOCK_WAIT)?;
    let locked = Transaction::new_unchecked(&second, TransactionBehavior::Immediate)?;
    let checkpointed = store.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?;
    all_in_file(checkpointed)?;
    cp(from, to)?;
    let whole = fs::metadata(from)?.len();
    let made = fs::metadata(to)
        .map_err(|err| format!("cp left no file: {err}"))?
        .len();
    drop(locked);
    if made != whole {
        return Err(format!("cp left {made} of {whole} bytes").into());
    }
    Connection::open(to)
        .and_then(|made| leave_wal(&made))
        .map_err(|err| format!("the clone does not open: {err}"))?;
    Ok(())
}

/// Refuses a checkpoint, as `wal_checkpoint` reports it, that left a frame out
/// of the store's file. One that lost to another says busy, with -1 for both
/// counts.
fn all_in_file((busy, frames, copied): (i64, i64, i64)) -> Result<(), NotCloned> {
    if busy == 0 && frames >= 0 && frames == copied {
        return Ok(());
    }
    Err(format!("the checkpoint put {copied} of {frames} frames in it, busy {busy}").into())
}

/// Clones `from` to `to`; on a volume that cannot clone, `cp` copies the
/// bytes, and writers wait for that.
///
/// A process of its own reads the file: closing a descriptor on it in this one
/// would drop the locks SQLite holds.
fn cp(from: &Path, to: &Path) -> Result<(), NotCloned> {
    let out = Command::new("/bin/cp")
        .arg("-c")
        .args([from, to])
        .output()
        .map_err(|err| format!("cp did not start: {err}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(format!("cp failed ({}): {}", out.status, said.trim()).into())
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
    #[cfg(target_os = "macos")]
    use std::path::PathBuf;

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

    #[test]
    fn a_checkpoint_that_left_a_frame_out_or_lost_to_another_is_refused() {
        assert!(all_in_file((0, 2, 2)).is_ok());
        assert!(all_in_file((0, 0, 0)).is_ok());
        assert!(all_in_file((0, 2, 1)).is_err());
        assert!(all_in_file((1, -1, -1)).is_err());
        assert!(all_in_file((0, -1, -1)).is_err(), "not in WAL mode");
    }

    /// A store of one row in a directory of its own, removed on drop.
    #[cfg(target_os = "macos")]
    struct Scratch {
        dir: PathBuf,
        store: Connection,
    }

    #[cfg(target_os = "macos")]
    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("tm-clone-{}", Uuid::now_v7()));
            fs::create_dir(&dir).unwrap();
            let store = Connection::open(dir.join("store.db")).unwrap();
            let seed = "PRAGMA journal_mode = WAL; CREATE TABLE t (n); INSERT INTO t VALUES (1)";
            store.execute_batch(seed).unwrap();
            Self { dir, store }
        }

        fn another(&self) -> Connection {
            let conn = Connection::open(self.dir.join("store.db")).unwrap();
            conn.busy_timeout(Duration::ZERO).unwrap();
            conn
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(target_os = "macos")]
    fn rows(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM t", [], |row| row.get(0))
            .unwrap()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_store_is_cloned_only_with_every_write_in_its_file() {
        let scratch = Scratch::new();
        let to = scratch.dir.join("whole.db");
        clone(&scratch.store, &to, cp).unwrap();
        assert_eq!(rows(&Connection::open(&to).unwrap()), 1);
        assert_eq!(fs::read(&to).unwrap()[18..20], [1, 1], "no WAL mark");

        let reader = scratch.another();
        reader.execute_batch("BEGIN").unwrap();
        assert_eq!(rows(&reader), 1);
        let insert = "INSERT INTO t VALUES (2)";
        scratch.store.execute_batch(insert).unwrap();
        let to = scratch.dir.join("held-back.db");
        let why = clone(&scratch.store, &to, cp).unwrap_err().to_string();
        assert!(why.starts_with("the checkpoint put "), "{why}");
        assert!(!to.exists());
        reader.execute_batch("COMMIT").unwrap();
        clone(&scratch.store, &to, cp).unwrap();
        assert_eq!(rows(&Connection::open(&to).unwrap()), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn no_other_connection_writes_while_the_store_is_cloned() {
        let scratch = Scratch::new();
        let other = scratch.another();
        let insert = "INSERT INTO t VALUES (2)";
        let to = scratch.dir.join("to.db");
        clone(&scratch.store, &to, |from, to| {
            let refused = other.execute_batch(insert).unwrap_err();
            let code = refused.sqlite_error_code();
            assert_eq!(code, Some(rusqlite::ErrorCode::DatabaseBusy));
            cp(from, to)
        })
        .unwrap();
        other.execute_batch(insert).unwrap();

        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let busy = clone(&scratch.store, &to, |_, _| panic!("not locked")).unwrap_err();
        let code = busy
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code);
        assert_eq!(code, Some(rusqlite::ErrorCode::DatabaseBusy));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_publish_copies_the_pages_when_cp_leaves_no_whole_file() {
        let left: [(&str, bool, Option<&[u8]>); 4] = [
            ("cp fails", false, None),
            ("cp fails part way", false, Some(b"not a store")),
            ("cp says it is done with no file", true, None),
            ("cp says it is done with an empty file", true, Some(b"")),
        ];
        for (case, done, bytes) in left {
            let scratch = Scratch::new();
            let seed = Store::open(&scratch.dir.join("tm.db")).unwrap();
            let path = scratch.dir.join("snapshot.db");
            let mut ran = false;
            let published = seed.publish_with(&path, |_, to| {
                ran = true;
                if let Some(bytes) = bytes {
                    fs::write(to, bytes).unwrap();
                }
                if done { Ok(()) } else { Err(case.into()) }
            });
            published.unwrap_or_else(|err| panic!("{case}: {err}"));
            assert!(ran, "{case}: cp did not run");
            let version: i64 = Connection::open(&path)
                .and_then(|conn| conn.query_row("PRAGMA user_version", [], |row| row.get(0)))
                .unwrap_or_else(|err| panic!("{case}: {err}"));
            assert_eq!(version, schema::PROJECTION_VERSION, "{case}");
        }
    }
}
