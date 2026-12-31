use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, ffi};
use tm_core::{Actor, Change, Op};
use tm_store::{Damaged, Draft, Store, StoreError, inspect};

use crate::support::{TempDir, unpassed};

/// A store of one Issue with a comment, the comment's operation, and a
/// connection to damage it by, without the trigger that keeps the log as
/// written.
fn seeded(dir: &TempDir) -> (Store, Op, Connection) {
    let mut store = Store::open(&dir.db()).unwrap();
    let jace = Actor::human("jace");
    let (project, _) = store.create_project(&jace, "TM", "Core").unwrap();
    let (issue, _) = store.create_issue(&jace, project, "task", "t").unwrap();
    let comment = Draft {
        actor: jace,
        project,
        subject: issue,
        change: Change::Comment {
            body: "a note".into(),
        },
    };
    let op = unpassed(store.append_all(vec![comment]).unwrap()).remove(0);
    let raw = Connection::open(dir.db()).unwrap();
    raw.execute_batch("DROP TRIGGER ops_immutable").unwrap();
    (store, op, raw)
}

fn damaged(dir: &TempDir) -> Vec<Damaged> {
    inspect(&dir.db(), false).unwrap().damaged
}

#[test]
fn a_record_changed_or_cut_short_is_damaged_and_no_other() {
    let changes = [
        ("payload = replace(payload, 'a note', 'a nope')", "hash"),
        ("payload = substr(payload, 1, 5)", "hash"),
        ("actor = 'codex'", "hash"),
        ("op_hash = zeroblob(32)", "hash"),
        ("elem = 'x'", "field and element"),
        ("op_id = x'00'", "UUID"),
    ];
    for (change, why) in changes {
        let dir = TempDir::new();
        let (store, _, raw) = seeded(&dir);
        assert_eq!(damaged(&dir), []);
        let sql = format!("UPDATE ops SET {change} WHERE kind = 'comment'");
        assert_eq!(raw.execute(&sql, []).unwrap(), 1, "{change}");
        let damaged = damaged(&dir);
        let [record] = &damaged[..] else {
            panic!("{change}: {damaged:?}");
        };
        assert_eq!(record.kind.as_deref(), Some("comment"), "{change}");
        assert!(record.reason.contains(why), "{change}: {}", record.reason);

        let mut out = Vec::new();
        let refused = store.export(&mut out, 0).unwrap_err();
        assert!(matches!(refused, StoreError::Corrupt(_)), "{refused:?}");
        assert_eq!(out, b"", "{change}: nothing is written before the refusal");
    }
}

#[test]
fn a_newer_tms_record_is_not_damaged() {
    let dir = TempDir::new();
    let (_store, mut op, raw) = seeded(&dir);
    op.payload = r#"{"kind":"from_the_future"}"#.into();
    let sql = "UPDATE ops SET payload = ?1, op_hash = ?2 WHERE op_id = ?3";
    let hash = op.op_hash();
    raw.execute(sql, (&op.payload, &hash[..], op.op_id.as_bytes()))
        .unwrap();
    let found = inspect(&dir.db(), false).unwrap();
    assert!(found.is_sound(), "{found:?}");
    assert!(found.ops.contains(&op.op_id));
}

/// The log then ends without a gap, and only the file shows the loss.
#[test]
fn a_last_record_only_one_index_still_lists_is_a_fault() {
    for name in ["ops_by_replica", "ops_target", "ops_server_position"] {
        let dir = TempDir::new();
        let (_store, _, raw) = seeded(&dir);
        let index = format!("FROM sqlite_schema WHERE name = '{name}'");
        let (root, sql): (i64, String) = raw
            .query_row(&format!("SELECT rootpage, sql {index}"), [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        raw.execute_batch(&format!(
            "DROP TRIGGER ops_append_only;
             PRAGMA writable_schema = ON;
             DELETE {index};
             PRAGMA writable_schema = RESET;
             DELETE FROM ops WHERE seq = (SELECT max(seq) FROM ops);
             PRAGMA writable_schema = ON;
             INSERT INTO sqlite_schema VALUES ('index', '{name}', 'ops', {root}, '{sql}');
             PRAGMA writable_schema = RESET;"
        ))
        .unwrap();
        let found = inspect(&dir.db(), false).unwrap();
        assert!(!found.faults.is_empty(), "{name}: {found:?}");
    }
}

/// Every position is there, so none is said to be gone.
#[test]
fn rows_out_of_order_leave_no_gap() {
    let dir = TempDir::new();
    let (store, _, raw) = seeded(&dir);
    let root: i64 = raw
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = 'ops'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    drop((store, raw));
    let mut bytes = std::fs::read(dir.db()).unwrap();
    let page = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
    // The pointers to a leaf page's rows follow its 8-byte header.
    let rows = usize::try_from(root - 1).unwrap() * page + 8;
    bytes.swap(rows, rows + 4);
    bytes.swap(rows + 1, rows + 5);
    std::fs::write(dir.db(), bytes).unwrap();
    let found = inspect(&dir.db(), false).unwrap();
    assert!(!found.faults.is_empty(), "{found:?}");
    assert!(found.log_is_sound(), "{found:?}");
}

/// SQLite's own code for each failure, since a test can hardly fill a disk.
#[test]
fn a_failure_of_the_machine_is_not_damage() {
    let sqlite =
        |code| StoreError::from(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None));
    let replayed = |source| StoreError::Replay {
        seq: 1,
        op_id: None,
        source: Box::new(source),
    };
    for code in [
        ffi::SQLITE_FULL,
        ffi::SQLITE_IOERR,
        ffi::SQLITE_CANTOPEN,
        ffi::SQLITE_BUSY,
        ffi::SQLITE_READONLY,
        ffi::SQLITE_NOMEM,
    ] {
        for err in [sqlite(code), replayed(sqlite(code))] {
            assert!(!err.is_damage(), "{err:?}");
        }
    }
    for code in [ffi::SQLITE_CORRUPT, ffi::SQLITE_NOTADB, ffi::SQLITE_ERROR] {
        for err in [sqlite(code), replayed(sqlite(code))] {
            assert!(err.is_damage(), "{err:?}");
        }
    }
}

#[test]
fn a_full_text_table_that_lost_its_settings_is_damage() {
    let dir = TempDir::new();
    let (_store, _, raw) = seeded(&dir);
    raw.execute_batch("DELETE FROM issue_text_config").unwrap();
    let found = inspect(&dir.db(), false).unwrap();
    assert!(!found.faults.is_empty(), "{found:?}");
    assert!(found.log_is_sound(), "{found:?}");
}

#[test]
fn a_file_with_a_page_overwritten_has_faults() {
    let dir = TempDir::new();
    let (store, _, raw) = seeded(&dir);
    assert!(inspect(&dir.db(), false).unwrap().is_sound());
    let root: u64 = raw
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = 'ops_target'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        .try_into()
        .unwrap();
    raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    drop((store, raw));
    let mut bytes = std::fs::read(dir.db()).unwrap();
    let page = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
    let at = usize::try_from(root - 1).unwrap() * page;
    bytes[at..at + page].fill(0xff);
    std::fs::write(dir.db(), bytes).unwrap();
    let found = inspect(&dir.db(), false).unwrap();
    assert!(!found.faults.is_empty(), "{found:?}");
    assert!(found.faults.iter().all(|fault| !fault.contains('\n')));
}

#[test]
fn a_record_gone_from_the_log_is_missed_wherever_it_was() {
    for (gone, why) in [
        ("seq = 1", "the log has no operation 1"),
        ("seq IN (2, 3)", "the log has no operations 2 to 3"),
    ] {
        let dir = TempDir::new();
        let (_store, _, raw) = seeded(&dir);
        raw.execute_batch(&format!(
            "DROP TRIGGER ops_append_only; DELETE FROM ops WHERE {gone}"
        ))
        .unwrap();
        let damaged = damaged(&dir);
        let [record] = &damaged[..] else {
            panic!("{gone}: {damaged:?}");
        };
        assert_eq!(record.reason, why);
        assert!(!inspect(&dir.db(), false).unwrap().log_is_sound());
    }
}

#[test]
fn a_file_this_process_may_not_read_is_not_damaged() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new();
    drop(seeded(&dir));
    std::fs::set_permissions(dir.db(), std::fs::Permissions::from_mode(0o000)).unwrap();
    let refused = inspect(&dir.db(), false).unwrap_err();
    assert!(refused.is_refused(), "{refused:?}");
}

#[test]
fn a_position_no_log_reaches_is_damage_not_a_panic() {
    let dir = TempDir::new();
    let (_store, _, raw) = seeded(&dir);
    raw.execute_batch(
        "DROP TRIGGER ops_position_frozen;
         UPDATE ops SET seq = 9223372036854775807 WHERE seq = (SELECT max(seq) FROM ops)",
    )
    .unwrap();
    assert_eq!(damaged(&dir).len(), 1);
}

#[test]
fn a_write_while_the_log_is_read_is_not_a_lost_record() {
    let dir = TempDir::new();
    let (mut store, op, _raw) = seeded(&dir);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let comment = Draft {
                    actor: Actor::human("jace"),
                    project: op.project,
                    subject: op.subject,
                    change: Change::Comment { body: "b".into() },
                };
                unpassed(store.append_all(vec![comment]).unwrap());
            }
        });
        let found: Vec<_> = (0..40)
            .map(|_| inspect(&dir.db(), false).unwrap())
            .filter(|found| !found.is_sound())
            .collect();
        stop.store(true, Ordering::Relaxed);
        assert_eq!(found, []);
    });
}

#[test]
fn a_store_another_process_holds_is_not_damaged() {
    let dir = TempDir::new();
    drop(seeded(&dir));
    let holder = Connection::open(dir.db()).unwrap();
    holder
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; CREATE TABLE held (n)")
        .unwrap();
    let refused = inspect(&dir.db(), false).unwrap_err();
    assert!(matches!(refused, StoreError::Busy(_)), "{refused:?}");
}
