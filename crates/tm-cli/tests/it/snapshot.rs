use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use tm_core::{Actor, Op, OpError};
use tm_store::workspace::Workspace;
use tm_store::{Store, StoreError};
use uuid::Uuid;

use crate::support::{Scratch, doc, initialized, tm};

fn snapshot(scratch: &Scratch, store: &Store) -> (PathBuf, Uuid) {
    let id = store.workspace_id().unwrap().unwrap();
    (Workspace::at(&scratch.home(), id).snapshot_path(), id)
}

fn titles(path: &std::path::Path, workspace: Uuid) -> Vec<String> {
    Store::open_snapshot(path, workspace)
        .unwrap()
        .connection()
        .prepare("SELECT title FROM issues ORDER BY title")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn create(scratch: &Scratch, repo: &std::path::Path) {
    let out = tm(
        scratch,
        repo,
        &["create", "--type", "task", "--title", "one"],
    );
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn writes_publish_the_snapshot_and_reads_do_not() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (path, workspace) = snapshot(&scratch, &store);
    assert!(titles(&path, workspace).is_empty(), "init published one");

    create(&scratch, &repo);
    assert_eq!(titles(&path, workspace), ["one"]);

    fs::remove_file(&path).unwrap();
    let reads = [
        &["list"][..],
        &["ready"],
        &["show", "TM-1"],
        &["prime"],
        &["undo", "--dry-run"],
    ];
    for read in reads {
        let out = tm(&scratch, &repo, read);
        assert!(out.status.success(), "{read:?}: {out:?}");
    }
    assert!(!path.exists(), "a read published");

    let out = tm(&scratch, &repo, &["move", "TM-1", "in_progress"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(titles(&path, workspace), ["one"]);
}

#[test]
fn rebuild_and_a_record_import_publish() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (path, workspace) = snapshot(&scratch, &store);

    fs::remove_file(&path).unwrap();
    let out = tm(&scratch, &repo, &["rebuild"]);
    assert!(out.status.success(), "{out:?}");
    assert!(path.exists());

    let records = scratch.0.join("records.jsonl");
    let record = json!({"_type": "issue", "source": "t:1", "project": "TM", "type": "task", "title": "imported", "status": "todo"});
    fs::write(&records, format!("{record}\n")).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["import", "--records", records.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(titles(&path, workspace), ["imported"]);
}

#[test]
fn restoring_an_export_publishes_into_a_new_or_existing_workspace() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (_, workspace) = snapshot(&scratch, &store);
    create(&scratch, &repo);
    let out = tm(&scratch, &repo, &["export"]);
    assert!(out.status.success(), "{out:?}");
    let file = scratch.0.join("export.jsonl");
    fs::write(&file, &out.stdout).unwrap();

    let other = Scratch::new();
    let path = Workspace::at(&other.home(), workspace).snapshot_path();
    let import = || tm(&other, &other.0, &["import", file.to_str().unwrap()]);
    let out = import();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(titles(&path, workspace), ["one"], "new Workspace");

    fs::remove_file(&path).unwrap();
    let out = import();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(titles(&path, workspace), ["one"], "existing Workspace");
}

#[test]
fn a_snapshot_reader_leaves_a_scheme_change_for_a_read_that_can_record_it() {
    const NOTICE: &str = "the Scheme changed since tm last read it here";
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (path, _) = snapshot(&scratch, &store);
    drop(store);
    create(&scratch, &repo);
    let dir = path.parent().unwrap().to_path_buf();
    let warnings = || {
        let out = tm(&scratch, &repo, &["--json", "list"]);
        assert!(out.status.success(), "{out:?}");
        doc(&out)["warnings"].to_string()
    };
    assert!(!warnings().contains(NOTICE));
    fs::write(
        dir.join("scheme.toml"),
        "[fields.area]\ntype = \"number\"\n",
    )
    .unwrap();
    unwritable(&dir, || {
        let read = warnings();
        assert!(read.contains("read from the Snapshot"), "{read}");
        assert!(!read.contains(NOTICE), "{read}");
    });
    assert!(warnings().contains(NOTICE));
}

/// Runs `test` with the Workspace's directory and store unwritable, then
/// makes them writable again so the scratch directory can be removed.
fn unwritable(dir: &std::path::Path, test: impl FnOnce()) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |path: &std::path::Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(&dir.join("store.db"), 0o444);
    mode(dir, 0o555);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
    mode(dir, 0o755);
    mode(&dir.join("store.db"), 0o644);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn reads_fall_back_to_the_snapshot_where_the_store_is_refused() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (path, _) = snapshot(&scratch, &store);
    drop(store);
    create(&scratch, &repo);
    let dir = path.parent().unwrap().to_path_buf();

    unwritable(&dir, || {
        let reads = [
            &["list"][..],
            &["ready"],
            &["show", "TM-1"],
            &["prime"],
            &["doctor"],
        ];
        for read in reads {
            let out = tm(&scratch, &repo, &[&["--json"], read].concat());
            // Doctor passes no store it did not read.
            assert_eq!(out.status.success(), read != ["doctor"], "{out:?}");
            let warning = doc(&out)["warnings"][0].as_str().unwrap().to_owned();
            assert!(
                warning.starts_with("read from the Snapshot published "),
                "{read:?}: {warning}"
            );
        }
        let listed = doc(&tm(&scratch, &repo, &["--json", "list"]));
        assert_eq!(listed["data"]["issues"][0]["key"], "TM-1");
        let found = doc(&tm(&scratch, &repo, &["--json", "list", "ONE"]));
        assert_eq!(
            found["data"]["issues"][0]["key"], "TM-1",
            "searched: {found}"
        );

        // Any reader denied every write, not only tm's immutable one.
        let plain = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let issues: i64 = plain
            .query_row("SELECT count(*) FROM issues", [], |row| row.get(0))
            .unwrap();
        assert_eq!(issues, 1);

        let out = tm(
            &scratch,
            &repo,
            &["--json", "create", "--type", "task", "--title", "two"],
        );
        assert!(!out.status.success());
        assert_eq!(doc(&out)["error"], "read_only", "{out:?}");
        assert!(
            doc(&out)["message"]
                .as_str()
                .unwrap()
                .ends_with("; run it where it may"),
            "{out:?}"
        );
        assert_eq!(doc(&out)["fix"], Value::Null);

        let out = tm(&scratch, &repo, &["--json", "export"]);
        assert!(!out.status.success(), "a backup is never the Snapshot");
        assert_eq!(doc(&out)["error"], "read_only", "{out:?}");
    });
}

#[test]
fn a_refused_store_without_a_snapshot_is_an_error() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (path, _) = snapshot(&scratch, &store);
    drop(store);
    fs::remove_file(&path).unwrap();

    unwritable(path.parent().unwrap(), || {
        let out = tm(&scratch, &repo, &["--json", "list"]);
        assert!(!out.status.success());
        assert_eq!(doc(&out)["error"], "read_only", "{out:?}");
        assert!(
            doc(&out)["message"]
                .as_str()
                .unwrap()
                .ends_with("; any write where tm may write the store publishes one"),
            "{out:?}"
        );
        assert_eq!(doc(&out)["fix"], Value::Null);
    });
}

#[test]
fn a_store_this_tm_cannot_read_is_not_read_from_the_snapshot() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    store
        .connection()
        .execute("UPDATE meta SET v = 99 WHERE k = 'format'", [])
        .unwrap();
    drop(store);

    let out = tm(&scratch, &repo, &["--json", "list"]);
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(doc(&out)["error"], "upgrade_required", "{out:?}");
}

/// Logs on `issue`'s `field`, as a newer tm would, an operation this one does
/// not know.
fn log_newer(store: &mut Store, issue: Uuid, field: Option<&str>) -> Uuid {
    let (_, op) = (store.create_project(&Actor::human("jace"), "TUI", "Terminal UI")).unwrap();
    let newer = Op {
        op_id: Uuid::now_v7(),
        subject: issue,
        kind: "add_widget".into(),
        payload: r#"{"kind":"add_widget","size":2}"#.into(),
        ..op.clone()
    };
    let conn = store.connection();
    conn.execute(
        "INSERT INTO ops (op_id, op_hash, kind, payload, issue_id, field, v, replica_id, actor, project,
                          hlc, base_seq, utc_ms, offset_min)
         SELECT ?2, ?3, ?4, ?5, ?6, ?7, v, replica_id, actor, project,
                hlc, base_seq, utc_ms, offset_min FROM ops WHERE op_id = ?1",
        rusqlite::params![
            op.op_id.as_bytes(),
            newer.op_id.as_bytes(),
            newer.op_hash(),
            newer.kind,
            newer.payload,
            newer.subject.as_bytes(),
            field
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO op_batches (op_id, batch) VALUES (?1, ?1)",
        [newer.op_id.as_bytes()],
    )
    .unwrap();
    newer.op_id
}

#[test]
fn what_a_newer_tm_wrote_asks_for_an_upgrade_wherever_it_is_read() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let issue = (store.create_issue(&jace, project, "task", "x")).unwrap().0;
    let newer = log_newer(&mut store, issue, None);
    let asks = |args: &[&str]| {
        let out = tm(&scratch, &repo, &[&["--json"], args].concat());
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let refused = doc(&out);
        assert_eq!(refused["error"], "upgrade_required", "{refused}");
        assert_eq!(refused["kind"], "add_widget", "{refused}");
        assert_eq!(refused["fix"], "upgrade tm", "{refused}");
        refused
    };

    // The tables are this tm's own, so nothing replays the log.
    asks(&["history", "TM-1"]);
    asks(&["undo", &newer.to_string()]);
    let handed = store.handed_by(newer);
    assert!(
        matches!(handed, Err(StoreError::Op(OpError::Unknown(_)))),
        "{handed:?}"
    );
    let file = scratch.0.join("newer.jsonl");
    let exported = tm(&scratch, &repo, &["export"]);
    assert!(exported.status.success(), "{exported:?}");
    fs::write(&file, &exported.stdout).unwrap();
    let refused = asks(&["import", file.to_str().unwrap()]);
    assert!(refused["line"].is_u64(), "{refused}");

    // Another tm's tables make this one replay it.
    (store.connection())
        .execute_batch("PRAGMA user_version = 1")
        .unwrap();
    drop(store);
    for args in [
        &["list"][..],
        &["doctor"],
        &["create", "--type", "task", "--title", "x"],
    ] {
        asks(args);
    }
}

#[test]
fn a_write_over_what_a_newer_tm_wrote_is_refused() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let jace = Actor::human("jace");
    let issue = (store.create_issue(&jace, project, "task", "kept"))
        .unwrap()
        .0;
    log_newer(&mut store, issue, Some("title"));
    let args = ["--json", "edit", "TM-1", "--set", "title=lost"];
    let refused = tm(&scratch, &repo, &args);
    assert_eq!(doc(&refused)["error"], "upgrade_required", "{refused:?}");
    let title = store.issue(issue).unwrap().unwrap().fields["title"].clone();
    assert_eq!(title, "kept");
}

#[test]
fn a_failed_publish_is_a_warning_after_the_stores_own() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    let (path, _) = snapshot(&scratch, &store);
    store
        .connection()
        .execute(
            "INSERT INTO unapplied (op_id, reason) VALUES (?1, ?2)",
            (Uuid::now_v7().as_bytes().to_vec(), "unknown field"),
        )
        .unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir_all(path.join("in-the-way")).unwrap();
    fs::write(scratch.home().join("exports"), "in the way").unwrap();
    let unapplied = "1 logged operation did not apply in full; tm doctor will list it";

    let out = tm(
        &scratch,
        &repo,
        &["--json", "create", "--type", "task", "--title", "one"],
    );
    assert!(out.status.success(), "the write stands: {out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let warnings = doc["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 3, "{doc}");
    assert_eq!(warnings[0], unapplied);
    assert!(
        warnings[1].as_str().unwrap().starts_with(&format!(
            "the read-only Snapshot was not updated: {}: ",
            path.display()
        )),
        "{doc}"
    );
    assert!(
        warnings[2]
            .as_str()
            .unwrap()
            .starts_with("today's backup was not written: "),
        "the backup's last: {doc}"
    );

    let out = tm(&scratch, &repo, &["--json", "comment", "TM-404", "x"]);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["warnings"],
        json!([unapplied]),
        "nothing written, nothing published"
    );
}
