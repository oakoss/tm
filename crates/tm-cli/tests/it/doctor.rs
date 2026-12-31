//! `tm doctor` on a damaged store: what it finds, and what it says each
//! backup holds.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support::{Scratch, data, doc, fixture, text, tm_command};

/// A Workspace holding an Issue `early` with a comment, backed up, then an
/// Issue `late`.
struct Damaged {
    scratch: Scratch,
    repo: PathBuf,
    home: PathBuf,
    dir: PathBuf,
    exports: PathBuf,
}

/// The day the backup is dated, before any a test can run on.
const BACKED_UP: &str = "2026-12-01.jsonl";

/// How many operations the backup holds, the log's first.
const EARLY: usize = 6;

/// How many the log holds after them, all on the Issue `late`.
const LATE: usize = 4;

impl Damaged {
    fn new() -> Self {
        let scratch = Scratch::new();
        let repo = fixture(&scratch, "repo");
        let home = scratch.home().join("home");
        fs::create_dir_all(&home).unwrap();
        // The backup is never old enough to be collected.
        let keep = format!("[backups]\nkeep_days = {}\n", u32::MAX);
        fs::write(home.join("config.toml"), keep).unwrap();
        let mut at = Self {
            scratch,
            repo,
            home,
            dir: PathBuf::new(),
            exports: PathBuf::new(),
        };
        let made = at.data(&["init", "--yes", "--key", "TM"]);
        let id = made["workspace"].as_str().unwrap();
        at.dir = at.home.join("workspaces").join(id);
        at.exports = at.home.join("exports").join(id);
        at.data(&["create", "--type", "task", "--title", "early"]);
        at.data(&["comment", "TM-1", "a note"]);
        let backup = at.export();
        let bytes = fs::read(&backup).unwrap();
        at.data(&["create", "--type", "task", "--title", "late"]);
        fs::remove_file(backup).unwrap();
        at.back_up(BACKED_UP, &bytes);
        at
    }

    fn command(&self, program: &str) -> Command {
        let mut command = if program == "tm" {
            tm_command()
        } else {
            Command::new(program)
        };
        let bin = Path::new(env!("CARGO_BIN_EXE_tm")).parent().unwrap();
        let path = std::env::var("PATH").unwrap();
        command
            .current_dir(&self.repo)
            .env("PATH", format!("{}:{path}", bin.display()))
            .env("TM_HOME", &self.home)
            .env("TM_ACTOR", "jace")
            .env("GIT_CONFIG_GLOBAL", self.scratch.git_config())
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn data(&self, args: &[&str]) -> Value {
        let out = self.command("tm").arg("--json").args(args).output();
        data(&out.unwrap())
    }

    /// Writes the day's backup.
    fn export(&self) -> PathBuf {
        let wrote = self.data(&["export", "--dated"]);
        PathBuf::from(wrote["file"].as_str().unwrap())
    }

    /// What doctor says of a store that is not healthy, as text and as JSON.
    fn doctor(&self) -> (String, Value) {
        let out = self.command("tm").arg("doctor").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let found = self.command("tm").args(["--json", "doctor"]).output();
        let found = found.unwrap();
        assert_eq!(found.status.code(), Some(1), "{found:?}");
        let found = doc(&found)["data"].clone();
        assert_eq!(found["healthy"], false, "{found}");
        (text(&out.stdout), found)
    }

    fn db(&self) -> PathBuf {
        self.dir.join("store.db")
    }

    fn back_up(&self, name: &str, bytes: &[u8]) {
        fs::write(self.exports.join(name), bytes).unwrap();
    }

    fn edit(&self, sql: &str) {
        Self::edit_file(&self.db(), sql);
    }

    /// Runs `sql` past the triggers that keep the log as written, which are
    /// put back, since tm refuses a store without them.
    fn edit_file(db: &Path, sql: &str) {
        let raw = Connection::open(db).unwrap();
        let guards =
            "SELECT name, sql FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'ops'";
        let guards: Vec<(String, String)> = raw
            .prepare(guards)
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (name, _) in &guards {
            raw.execute_batch(&format!("DROP TRIGGER {name}")).unwrap();
        }
        raw.execute_batch(sql).unwrap();
        for (_, guard) in &guards {
            raw.execute_batch(guard).unwrap();
        }
    }

    /// The store file with its log checkpointed, and where the first page of a
    /// table or index lies in it.
    fn page(&self, name: &str) -> (Vec<u8>, usize, usize) {
        let raw = Connection::open(self.db()).unwrap();
        let sql = "SELECT rootpage FROM sqlite_schema WHERE name = ?1";
        let root: i64 = raw.query_row(sql, [name], |row| row.get(0)).unwrap();
        raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        drop(raw);
        let bytes = fs::read(self.db()).unwrap();
        let page = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
        (bytes, usize::try_from(root - 1).unwrap() * page, page)
    }

    fn overwrite(&self, name: &str) {
        let (mut bytes, at, page) = self.page(name);
        bytes[at..at + page].fill(0xff);
        fs::write(self.db(), bytes).unwrap();
    }

    /// Lowers the count of rows on the first page of a table or index by one,
    /// which hides its last row.
    fn hide_a_row(&self, name: &str) {
        let (mut bytes, at, _) = self.page(name);
        let count = u16::from_be_bytes([bytes[at + 3], bytes[at + 4]]) - 1;
        bytes[at + 3..at + 5].copy_from_slice(&count.to_be_bytes());
        fs::write(self.db(), bytes).unwrap();
    }
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_sound_store_says_whether_its_newest_backup_can_be_read() {
    let at = Damaged::new();
    let healthy = || {
        let out = at.command("tm").arg("doctor").output().unwrap();
        assert!(out.status.success(), "a backup is no fault: {out:?}");
        let out = (text(&out.stdout), text(&out.stderr));
        let found = at.command("tm").args(["--json", "doctor"]).output();
        (out, doc(&found.unwrap()))
    };
    let backup = at.exports.join(BACKED_UP);
    let good = fs::read(&backup).unwrap();
    let kept = ["2026-12-02-kept-2.jsonl", "2026-12-02-kept.jsonl"];
    let kept = kept.map(|name| at.exports.join(name));
    for kept in &kept {
        fs::write(kept, "damaged").unwrap();
    }
    let ((said, warned), found) = healthy();
    assert!(
        said.contains("newest backup: 2026-12-01, readable\n"),
        "{said}"
    );
    let told = format!(
        "until a person deletes them:\n  {}\n  {}\n",
        kept[0].display(),
        kept[1].display()
    );
    assert!(said.contains(&told), "{said}");
    assert_eq!(warned, "");
    let data = &found["data"];
    assert_eq!(
        data["newest_backup"],
        json!({ "date": "2026-12-01", "path": backup.to_str(), "extra": 0, "unread": null })
    );
    assert_eq!(data["kept_backups"], json!([&kept[0], &kept[1]]));
    assert!(data["backups"].is_null(), "{data}");

    fs::write(&backup, &good[..good.len() - 20]).unwrap();
    let ((said, warned), found) = healthy();
    assert!(said.contains("newest backup: 2026-12-01, not usable\n"));
    let start = format!(
        "the newest backup, {}, cannot be restored: ",
        backup.display()
    );
    let end = "in case it can be mended, then tm export --dated writes a fresh one";
    assert!(warned.contains(&start) && warned.contains(end), "{warned}");
    let warning = found["warnings"][0].as_str().unwrap();
    assert!(warning.starts_with(&start) && warning.ends_with(end));
    let newest = &found["data"]["newest_backup"];
    assert!(newest["unread"].is_string() && newest["extra"].is_null());
    // The remedy it names is one.
    at.export();
    assert!(healthy().0.0.contains(", readable\n"));

    // Text from the file cannot drive the terminal.
    let newest = at.export();
    let forged = fs::read_to_string(&newest).unwrap().replacen(
        r#""format":"tm-export""#,
        r#""format":"\u001b[31mFORGED\nline""#,
        1,
    );
    fs::write(&newest, forged).unwrap();
    let ((_, warned), _) = healthy();
    assert!(warned.contains("FORGED"), "{warned}");
    assert!(!warned.contains('\u{1b}'), "{warned:?}");
    assert_eq!(warned.lines().count(), 1, "{warned}");
}

fn today() -> jiff::civil::Date {
    jiff::ZonedDateTime::now().date()
}

/// `tm export --dated` compares with no other, so its remedy would not help.
#[test]
fn what_the_dated_export_passes_over_doctor_does_too_and_says_so() {
    let at = Damaged::new();
    let report = || {
        let out = at.command("tm").arg("doctor").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        (text(&out.stdout), text(&out.stderr))
    };
    let taken = at.exports.join(format!("{}.jsonl", today()));
    fs::create_dir(&taken).unwrap();
    at.back_up("2999-01-01.jsonl", b"damaged");
    let folder = at.exports.join("2026-12-03-kept.jsonl");
    fs::create_dir(&folder).unwrap();
    let (said, warned) = report();
    assert!(said.contains("newest backup: 2026-12-01, readable\n"));
    assert!(!said.contains("kept"), "{said}");
    for (name, why) in [
        (
            taken.as_path(),
            "is not a file tm wrote; move it away, since tm takes no daily backup while",
        ),
        (
            &at.exports.join("2999-01-01.jsonl"),
            "is dated later than today, so it was passed over",
        ),
        (&folder, "is not a file tm wrote, so it was passed over"),
    ] {
        let told = format!("{} {why}", name.display());
        assert!(warned.contains(&told), "{warned}");
    }

    // None that is current is not none at all.
    fs::remove_dir(&folder).unwrap();
    fs::remove_dir(&taken).unwrap();
    fs::remove_file(at.exports.join(BACKED_UP)).unwrap();
    assert!(report().0.contains("no current backup\n"));
    let kept = at.exports.join("2026-12-02-kept.jsonl");
    fs::rename(at.exports.join("2999-01-01.jsonl"), kept).unwrap();
    assert!(report().0.contains("no current backup\n"));
}

#[test]
fn backups_that_cannot_be_looked_at_are_not_none() {
    let at = Damaged::new();
    let report = || {
        let out = at.command("tm").arg("doctor").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let found = at.command("tm").args(["--json", "doctor"]).output();
        (text(&out.stdout), doc(&found.unwrap()))
    };
    let unseen = |why: &str| {
        let (said, found) = report();
        assert!(!said.contains("backup"), "{said}");
        assert!(found["data"]["kept_backups"].is_null(), "{found}");
        let warning = found["warnings"][0].as_str().unwrap();
        assert!(warning.starts_with("the backups could not be read: "));
        assert!(warning.contains(why), "{warning}");
    };
    mode(&at.exports, 0o000);
    unseen("Permission denied");
    mode(&at.exports, 0o755);

    // As on a disk that is not mounted, linked at either level.
    let whole = at.exports.parent().unwrap();
    let elsewhere = at.home.join("elsewhere");
    for link in [&at.exports, whole] {
        fs::rename(link, &elsewhere).unwrap();
        symlink(at.home.join("unmounted"), link).unwrap();
        unseen("links to something missing");
        fs::remove_file(link).unwrap();
        fs::rename(&elsewhere, link).unwrap();
    }
    // A link that works holds none for a Workspace not yet backed up.
    fs::remove_dir_all(&at.exports).unwrap();
    fs::rename(whole, &elsewhere).unwrap();
    symlink(&elsewhere, whole).unwrap();
    let (said, found) = report();
    assert!(said.contains("no backups\n"), "{said}");
    assert_eq!(found["data"]["kept_backups"], json!([]));
}

/// Nothing in the store shows them gone, so it still reads as sound.
#[test]
fn records_the_store_lost_without_a_trace_are_missed_against_the_newest_backup() {
    for (lost, told) in [(LATE, "4 records"), (1, "1 record")] {
        let at = Damaged::new();
        let backup = at.export();
        let left = EARLY + LATE - lost;
        at.edit(&format!("DELETE FROM ops WHERE seq > {left}"));
        // Written since, so the log is as long as the backup again.
        for _ in 0..lost {
            at.data(&["comment", "TM-1", "since"]);
        }
        let out = at.command("tm").args(["--json", "doctor"]).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{out:?}");
        let found = doc(&out);
        let data = &found["data"];
        assert_eq!(data["damaged"], json!([]), "{data}");
        assert_eq!(data["newest_backup"]["extra"], lost, "{data}");
        let told = format!(
            "the newest backup, {}, holds {told} the store does not: ",
            backup.display()
        );
        let warning = found["warnings"][0].as_str().unwrap();
        assert!(warning.starts_with(&told), "{warning}");
    }
}

#[test]
fn a_damaged_record_is_named_and_the_backups_compared() {
    let at = Damaged::new();
    at.edit("UPDATE ops SET payload = replace(payload, 'a note', 'a nope') WHERE kind = 'comment'");
    let (said, found) = at.doctor();
    let [record] = &found["damaged"].as_array().unwrap()[..] else {
        panic!("{found}");
    };
    assert_eq!(
        (&record["key"], &record["kind"], &found["file_faults"]),
        (&json!("TM-1"), &json!("comment"), &json!([]))
    );
    assert!(record["op_id"].is_string() && record["subject"].is_string());
    // Every backup is listed below, and no export would work.
    assert!(!said.contains("newest backup"), "{said}");
    assert!(found["newest_backup"].is_null() && found["kept_backups"].is_null());
    let backup = at.exports.join(BACKED_UP);
    let backup = backup.display();
    assert_eq!(
        found["backups"],
        json!([{
            "path": backup.to_string(),
            "operations": EARLY,
            "lacks": LATE,
            "extra": 0,
            "uncompared": 0,
            "unread": null,
        }])
    );
    assert!(
        said.starts_with("damaged records in the log:\n  TM-1  comment  "),
        "{said}"
    );
    assert!(said.contains("tm rebuild cannot mend"), "{said}");
    let listed = format!("read from the log:\n  {backup}  lacks {LATE}\nan Agent stops here: ");
    assert!(said.contains(&listed), "{said}");
    assert!(!said.contains("every logged operation applied"), "{said}");
}

#[test]
fn a_damaged_file_is_told_apart_from_the_log_it_holds() {
    for index in [
        "ops_target",
        "ops_by_replica",
        "ops_server_position",
        "issues",
    ] {
        let at = Damaged::new();
        at.overwrite(index);
        let (said, found) = at.doctor();
        assert_eq!(found["damaged"], json!([]), "{index}: {said}");
        assert_eq!(found["backups"][0]["lacks"], LATE, "{index}: {said}");
        for line in [
            "the database file is damaged:\n",
            "every record read from the log is sound\n",
        ] {
            assert!(said.contains(line), "{index}: {said}");
        }
        for line in ["fits its Scheme", "tm rebuild"] {
            assert!(!said.contains(line), "no all-clear, {index}: {said}");
        }
    }
}

#[test]
fn a_store_that_does_not_open_still_has_its_backups_compared() {
    for damage in ["meta", "unapplied", "ops", "not a database", "gone"] {
        let at = Damaged::new();
        match damage {
            "not a database" => fs::write(at.db(), "hello".repeat(2_000)).unwrap(),
            "gone" => fs::remove_file(at.db()).unwrap(),
            page => at.overwrite(page),
        }
        let refused = at.command("tm").args(["--json", "list"]).output().unwrap();
        let refused = doc(&refused);
        assert_eq!(refused["fix"], "tm doctor", "{damage}: {refused}");
        let (said, found) = at.doctor();
        assert!(found["file_faults"][0].is_string(), "{damage}: {found}");
        assert_eq!(found["backups"][0]["operations"], EARLY, "{damage}: {said}");
        let read = matches!(damage, "meta" | "unapplied");
        assert_eq!(
            said.contains("every record read from the log is sound"),
            read,
            "{damage}: {said}"
        );
    }

    let at = Damaged::new();
    at.edit("DELETE FROM meta");
    let (said, found) = at.doctor();
    assert_eq!(found["backups"][0]["lacks"], LATE, "{said}");
}

#[test]
fn a_table_to_make_again_is_left_to_rebuild_unless_the_log_is_damaged() {
    let at = Damaged::new();
    at.edit("DROP TABLE unapplied");
    let out = at.command("tm").args(["--json", "doctor"]).output();
    assert_eq!(doc(&out.unwrap())["fix"], "tm rebuild");
    at.edit("UPDATE ops SET actor = 'codex' WHERE kind = 'comment'");
    let (_, found) = at.doctor();
    assert_eq!(found["damaged"][0]["kind"], "comment");
}

/// A person reads which backup holds what, so every file named as one is
/// there, and one that reads as none says why.
#[test]
fn every_backup_is_listed_newest_first_with_what_it_holds() {
    let at = Damaged::new();
    let older = fs::read_to_string(at.exports.join(BACKED_UP)).unwrap();
    let full = at.export();
    fs::rename(full, at.exports.join("2026-12-02-kept-2.jsonl")).unwrap();
    at.back_up("2026-12-01-kept.jsonl", older.as_bytes());
    let id = at.dir.file_name().unwrap().to_str().unwrap();
    let other = older.replace(id, "01a2c93c-d233-70b5-a154-64af10c0cc05");
    at.back_up("2031-01-01.jsonl", other.as_bytes());
    let lines: Vec<&str> = older.lines().collect();
    at.back_up("2031-01-02.jsonl", lines[..4].join("\n").as_bytes());
    at.back_up("2031-01-03.jsonl", older.as_bytes());
    let unread = at.exports.join("2031-01-03.jsonl");
    mode(&unread, 0o000);
    at.back_up("notes.jsonl", older.as_bytes());
    // Reading it would hang.
    let pipe = Command::new("mkfifo")
        .arg(at.exports.join("2026-11-30.jsonl"))
        .status();
    assert!(pipe.unwrap().success());

    // The tail goes without a trace, and only a backup shows it.
    at.edit(&format!("DELETE FROM ops WHERE seq > {EARLY}"));
    at.overwrite("ops_target");
    let (said, found) = at.doctor();
    let listed = found["backups"].as_array().unwrap();
    let of = |entry: &Value| {
        let path = Path::new(entry["path"].as_str().unwrap());
        path.file_name().unwrap().to_str().unwrap().to_owned()
    };
    assert_eq!(
        listed.iter().map(of).collect::<Vec<_>>(),
        [
            "2031-01-03.jsonl",
            "2031-01-02.jsonl",
            "2031-01-01.jsonl",
            "2026-12-02-kept-2.jsonl",
            BACKED_UP,
            "2026-12-01-kept.jsonl",
            "2026-11-30.jsonl",
        ]
    );
    assert_eq!(listed[6]["unread"], "is not a file tm wrote");
    for (entry, why) in listed.iter().zip([
        "could not be read: ",
        "cannot be restored: ",
        "holds another Workspace, ",
    ]) {
        assert!(entry["lacks"].is_null(), "{entry}");
        assert!(entry["unread"].as_str().unwrap().starts_with(why));
    }
    assert_eq!(
        (&listed[3]["lacks"], &listed[3]["extra"]),
        (&json!(0), &json!(LATE))
    );
    assert_eq!(
        (&listed[4]["lacks"], &listed[4]["extra"]),
        (&json!(0), &json!(0))
    );
    let fuller = format!("  holds them all, and {LATE} not found there\n");
    assert!(said.contains(&fuller), "{said}");
}

#[test]
fn doctor_writes_nothing_beside_a_damaged_store() {
    let at = Damaged::new();
    let backup = at.exports.join(BACKED_UP);
    let bytes = fs::read(&backup).unwrap();
    let _ = fs::remove_file(at.exports.join(".lock"));
    symlink(&backup, at.exports.join(".lock")).unwrap();
    let names = |dir: &Path| -> Vec<_> {
        let entries = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = (names(&at.home), names(&at.exports));
    at.overwrite("ops_target");
    at.edit("UPDATE ops SET actor = 'codex' WHERE kind = 'comment'");
    at.doctor();
    assert_eq!((names(&at.home), names(&at.exports)), before);
    assert_eq!(fs::read(&backup).unwrap(), bytes);
}

#[test]
fn no_backup_is_told_apart_from_backups_that_cannot_be_read() {
    let at = Damaged::new();
    at.edit("UPDATE ops SET actor = 'codex' WHERE kind = 'comment'");
    mode(&at.exports, 0o000);
    let (said, found) = at.doctor();
    mode(&at.exports, 0o755);
    let why = found["backups"][0]["unread"].as_str().unwrap();
    assert!(why.starts_with("could not be read: "), "{why}");
    assert!(!said.contains("it has no backups"), "{said}");
    fs::remove_dir_all(&at.exports).unwrap();
    let (said, found) = at.doctor();
    assert!(said.contains("it has no backups\n"), "{said}");
    assert_eq!(found["backups"], json!([]));
}

#[test]
fn a_sound_store_a_newer_tm_wrote_is_not_called_damaged() {
    let at = Damaged::new();
    at.edit("UPDATE meta SET v = 999 WHERE k = 'format'");
    let out = at.command("tm").arg("doctor").output().unwrap();
    let said = text(&out.stdout) + &text(&out.stderr);
    assert!(said.contains("upgrade tm"), "{said}");
    assert!(!said.contains("damaged"), "{said}");
}

/// Capped at no file size, every write fails as on a full disk.
#[test]
fn a_store_that_fails_for_want_of_disk_is_not_called_damaged() {
    let at = Damaged::new();
    let raw = Connection::open(at.db()).unwrap();
    // A store of another build is rebuilt as it opens, which writes.
    raw.execute_batch("PRAGMA user_version = 1").unwrap();
    drop(raw);
    let script = "trap '' XFSZ; ulimit -f 0; tm doctor | cat";
    let out = at.command("bash").args(["-c", script]).output().unwrap();
    let said = text(&out.stdout) + &text(&out.stderr);
    assert!(said.contains("error"), "{said}");
    assert!(!said.contains("damaged"), "{said}");
    assert_eq!(at.data(&["doctor"])["healthy"], true);
}

/// The Snapshot is read when tm may not open the store, and says nothing of
/// whether the store is damaged.
#[test]
fn a_store_only_its_snapshot_speaks_for_is_neither_passed_nor_failed() {
    for (damage, said) in [
        ("none", "only the Snapshot was read"),
        ("a page", "\nthe Snapshot's file is damaged:\n"),
        ("a record", "\ndamaged records in the Snapshot's log:\n"),
        (
            "not a database",
            "run tm doctor where tm may open the store",
        ),
    ] {
        let at = Damaged::new();
        let snapshot = at.dir.join("snapshot.db");
        if damage == "a page" {
            let (_, from, page) = at.page("ops_target");
            let mut bytes = fs::read(&snapshot).unwrap();
            bytes[from..from + page].fill(0xff);
            fs::write(&snapshot, bytes).unwrap();
        } else if damage == "a record" {
            Damaged::edit_file(&snapshot, "UPDATE ops SET actor = 'codex' WHERE seq = 3");
        } else if damage != "none" {
            fs::write(&snapshot, "hello".repeat(2_000)).unwrap();
        }
        mode(&at.db(), 0o444);
        mode(&at.dir, 0o555);
        let out = at.command("tm").arg("doctor").output().unwrap();
        mode(&at.dir, 0o755);
        mode(&at.db(), 0o644);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let printed = text(&out.stdout) + &text(&out.stderr);
        assert!(printed.contains(said), "{damage}: {printed}");
        for line in [
            "backups",
            "fix: tm doctor",
            "every logged operation",
            "tm rebuild",
            "the database file",
        ] {
            assert!(!printed.contains(line), "{damage}: {printed}");
        }
        let sound = at.data(&["doctor"]);
        assert_eq!(
            (&sound["healthy"], &sound["store_checked"]),
            (&json!(true), &json!(true))
        );
    }
}

#[test]
fn a_row_the_file_no_longer_counts_is_found() {
    let at = Damaged::new();
    at.hide_a_row("ops_target");
    let (_, found) = at.doctor();
    let faults = found["file_faults"].as_array().unwrap();
    assert!(
        faults.contains(&json!("wrong # of entries in index ops_target")),
        "{faults:?}"
    );
    assert!(
        faults
            .iter()
            .all(|fault| !fault.as_str().unwrap().starts_with("***"))
    );

    let at = Damaged::new();
    at.hide_a_row("ops");
    let (said, _) = at.doctor();
    assert!(said.contains("wrong # of entries in index"), "{said}");
}

/// The export counts what it writes, not what a damaged index lists.
#[test]
fn a_sound_log_is_exported_whole_past_an_index_missing_a_row() {
    let at = Damaged::new();
    at.hide_a_row("sqlite_autoindex_ops_1");
    let exported = at.command("tm").arg("export").output().unwrap();
    assert!(exported.status.success(), "{exported:?}");
    let file = at.scratch.home().join("export.jsonl");
    fs::write(&file, exported.stdout).unwrap();
    fs::remove_dir_all(&at.dir).unwrap();
    let restored = at.data(&["import", file.to_str().unwrap()]);
    assert_eq!(restored["ops"], EARLY + LATE, "{restored}");
}

/// A record whose id cannot be read is in no comparison, which would else
/// pass for a backup that holds it.
#[test]
fn a_record_without_an_id_is_said_not_to_be_compared() {
    let at = Damaged::new();
    at.edit(&format!("DELETE FROM ops WHERE seq > {EARLY} + 1"));
    at.edit(&format!(
        "UPDATE ops SET op_id = x'00' WHERE seq = {EARLY} + 1"
    ));
    let (said, found) = at.doctor();
    let backup = &found["backups"][0];
    assert_eq!(
        (&backup["lacks"], &backup["uncompared"]),
        (&json!(0), &json!(1))
    );
    let told = "read from the log:\n  1 read without an id, so not compared\n";
    assert!(said.contains(told), "{said}");
}

#[test]
fn a_damaged_record_sends_whoever_meets_it_to_doctor() {
    let at = Damaged::new();
    at.edit("UPDATE ops SET payload = substr(payload, 1, 5) WHERE kind = 'comment'");
    for args in [
        &["export", "--dated"][..],
        &["export"],
        &["rebuild"],
        &["history", "TM-1"],
    ] {
        let out = at.command("tm").arg("--json").args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let refused = doc(&out);
        assert_eq!(refused["fix"], "tm doctor", "{args:?}: {refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(
            !message.contains("line ") && !message.contains("column"),
            "{message}"
        );
    }
    fs::remove_dir_all(&at.exports).unwrap();
    let out = at
        .command("tm")
        .args(["--json", "comment", "TM-1", "later"])
        .output();
    let wrote = doc(&out.unwrap());
    let warned = wrote["warnings"][0].as_str().unwrap();
    assert!(
        warned.starts_with("today's backup was not written: "),
        "{warned}"
    );
    assert!(warned.ends_with("; tm doctor"), "{warned}");
}
