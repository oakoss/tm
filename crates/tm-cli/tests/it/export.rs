use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};

use serde_json::{Value, json};
use tm_core::Actor;
use tm_store::workspace::{PathProject, RepoFile};

use crate::support::{Scratch, doc, initialized, text, tm, tm_command};

/// `tm` on another machine: the same repo, another `TM_HOME`.
fn elsewhere(scratch: &Scratch, home: &Path, dir: &Path, args: &[&str]) -> Output {
    tm_command()
        .args(args)
        .current_dir(dir)
        .env("TM_HOME", home)
        .env("TM_ACTOR", "jace")
        .env("GIT_CONFIG_GLOBAL", scratch.git_config())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn a_missing_table_names_the_rebuild_that_makes_it_again() {
    let create = ["--json", "create", "--type", "task", "--title", "t"];
    // issue_text is reached only through a trigger, which names it main.issue_text.
    for (table, words) in [
        ("issues", &["--json", "list"][..]),
        ("unapplied", &["--json", "list"]),
        ("issue_text", &create),
    ] {
        let scratch = Scratch::new();
        let (repo, store, _) = initialized(&scratch);
        store
            .connection()
            .execute_batch(&format!("DROP TABLE {table}"))
            .unwrap();
        drop(store);
        let refused = doc(&tm(&scratch, &repo, words));
        assert_eq!(refused["error"], "missing_table", "{refused}");
        assert_eq!(refused["table"], table);
        assert_eq!(refused["fix"], "tm rebuild");
        let rebuilt = tm(&scratch, &repo, &["--json", "rebuild"]);
        assert!(rebuilt.status.success(), "{table}: {rebuilt:?}");
        assert!(tm(&scratch, &repo, &["list"]).status.success(), "{table}");
    }
}

#[test]
fn a_dated_export_lands_in_tms_home_once_per_change() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let dated = |scratch: &Scratch| {
        let out = tm(scratch, &repo, &["--json", "export", "--dated"]);
        assert!(out.status.success(), "{out:?}");
        doc(&out)["data"].clone()
    };

    let first = dated(&scratch);
    assert_eq!(first["written"], true, "{first}");
    let file = Path::new(first["file"].as_str().unwrap()).to_owned();
    assert!(
        file.starts_with(scratch.home().join("exports")),
        "under tm's home: {}",
        file.display()
    );
    let date = file.file_stem().unwrap().to_str().unwrap();
    assert!(
        jiff::civil::Date::strptime("%Y-%m-%d", date).is_ok(),
        "named by date: {date}"
    );
    let written = fs::read(&file).unwrap();
    assert_eq!(
        tm_store::read_export(&mut written.as_slice()).unwrap().1 as u64,
        first["ops"].as_u64().unwrap(),
        "readable as an export"
    );

    let again = dated(&scratch);
    assert_eq!(again["written"], false, "nothing changed: {again}");
    assert_eq!(again["file"], first["file"]);
    assert_eq!(fs::read(&file).unwrap(), written, "left as it was");

    let out = tm(
        &scratch,
        &repo,
        &["create", "--type", "task", "--title", "new"],
    );
    assert!(out.status.success(), "{out:?}");
    let changed = dated(&scratch);
    assert_eq!(changed["written"], true, "{changed}");
    assert_eq!(
        changed["file"], first["file"],
        "the same day's file, replaced"
    );
    assert!(changed["ops"].as_u64() > first["ops"].as_u64());
    let dir = file.parent().unwrap();
    let staged: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".tm-import-"))
        .collect();
    assert_eq!(
        staged,
        Vec::<std::ffi::OsString>::new(),
        "no staged copy left"
    );

    let out = tm(&scratch, &repo, &["export", "--dated"]);
    assert_eq!(
        text(&out.stdout),
        format!("Nothing changed since {}; wrote nothing\n", file.display())
    );

    // A file dated after today, from a clock that ran ahead, is passed over.
    fs::write(dir.join("2999-01-01.jsonl"), &written).unwrap();
    assert_eq!(dated(&scratch)["written"], false);

    // A backup whose header would not restore is replaced, though its body matches.
    let held = fs::read_to_string(&file).unwrap();
    let body = held.split_once('\n').unwrap().1;
    fs::write(&file, format!("{{not a header\n{body}")).unwrap();
    assert_eq!(dated(&scratch)["written"], true);
    let restored = fs::read(&file).unwrap();
    assert!(tm_store::read_export(&mut restored.as_slice()).is_ok());
}

/// A repo with two Issues, a Link, a comment and its retraction; and its
/// export, saved to a file.
fn exported(scratch: &Scratch) -> (std::path::PathBuf, std::path::PathBuf) {
    let (repo, _store, _) = initialized(scratch);
    for title in ["first", "second"] {
        let out = tm(
            scratch,
            &repo,
            &["create", "--type", "task", "--title", title],
        );
        assert!(out.status.success(), "{out:?}");
    }
    tm(scratch, &repo, &["link", "TM-1", "blocks", "TM-2"]);
    let out = tm(scratch, &repo, &["--json", "comment", "TM-1", "said"]);
    let batch = doc(&out)["data"]["batch"].as_str().unwrap().to_owned();
    tm(scratch, &repo, &["undo", &batch]);
    let out = tm(scratch, &repo, &["export"]);
    assert!(out.status.success(), "{out:?}");
    let file = scratch.0.join("backup.jsonl");
    fs::write(&file, &out.stdout).unwrap();
    (repo, file)
}

#[test]
fn a_fresh_clone_restores_its_workspace_from_an_export() {
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch);
    let home = scratch.0.join("other-home");
    let file = file.to_str().unwrap();

    let out = elsewhere(&scratch, &home, &repo, &["--json", "list"]);
    assert_eq!(doc(&out)["error"], "unknown_workspace", "{out:?}");
    assert_eq!(doc(&out)["fix"], "tm import FILE");
    let out = elsewhere(
        &scratch,
        &home,
        &repo,
        &["--json", "import", "--records", file, "--dry-run"],
    );
    assert_eq!(doc(&out)["error"], "unknown_workspace", "{out:?}");

    let out = elsewhere(
        &scratch,
        &home,
        &repo,
        &["--json", "import", file, "--dry-run"],
    );
    assert_eq!(doc(&out)["data"]["created"], true, "{out:?}");
    assert!(!home.join("workspaces").exists(), "a dry run makes nothing");

    let out = elsewhere(&scratch, &home, &repo, &["--json", "import", file]);
    let restored = doc(&out);
    assert_eq!(restored["data"]["already_held"], false, "{out:?}");
    assert!(
        restored["warnings"][0]
            .as_str()
            .unwrap()
            .contains("stop using tm"),
        "{restored}"
    );
    for args in [["--json", "show", "TM-1"], ["--json", "list", "sort:key"]] {
        assert_eq!(
            doc(&elsewhere(&scratch, &home, &repo, &args)),
            doc(&tm(&scratch, &repo, &args)),
            "{args:?}"
        );
    }

    let out = elsewhere(&scratch, &home, &repo, &["export"]);
    let after_header =
        |bytes: &[u8]| -> Vec<String> { text(bytes).lines().skip(1).map(str::to_owned).collect() };
    let first = after_header(&fs::read(file).unwrap());
    let again = after_header(&out.stdout);
    assert_eq!(again, first, "the same log exports the same lines");

    let out = elsewhere(&scratch, &home, &repo, &["--json", "import", file]);
    assert_eq!(doc(&out)["data"]["already_held"], true, "{out:?}");

    elsewhere(
        &scratch,
        &home,
        &repo,
        &["create", "--type", "task", "--title", "since"],
    );
    let out = elsewhere(&scratch, &home, &repo, &["import", file]);
    let said = text(&out.stdout);
    assert!(
        said.contains(" already holds this export and ")
            && said.ends_with(" newer operations; nothing to restore\n"),
        "{said}"
    );
    let warned = text(&out.stderr);
    assert!(warned.contains("was not taken back"), "{warned}");
    assert!(!warned.contains("cut short"), "{warned}");

    let whole = fs::read_to_string(file).unwrap();
    let (header, rest) = whole.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    for count in ["ops", "issues"] {
        header.as_object_mut().unwrap().remove(count).unwrap();
    }
    let uncounted = scratch.0.join("uncounted.jsonl");
    fs::write(&uncounted, format!("{header}\n{rest}")).unwrap();
    let args = ["--json", "import", uncounted.to_str().unwrap()];
    let held = doc(&elsewhere(&scratch, &home, &repo, &args));
    assert_eq!(held["data"]["already_held"], true, "{held}");
    let records = [&args[..2], &["--records", "--dry-run", args[2]]].concat();
    let recorded = doc(&elsewhere(&scratch, &home, &repo, &records));
    for warned in [&held, &recorded] {
        let warnings = warned["warnings"].to_string();
        assert!(
            warnings.contains("cannot tell whether the file was cut short"),
            "{warned}"
        );
    }
    // Holding all this store does, it is whole.
    let held = doc(&tm(&scratch, &repo, &args));
    assert_eq!(held["warnings"], serde_json::json!([]), "{held}");

    let out = elsewhere(&scratch, &home, &repo, &["export"]);
    let ahead = scratch.0.join("ahead.jsonl");
    fs::write(&ahead, &out.stdout).unwrap();
    let args = ["--json", "import", ahead.to_str().unwrap()];
    let refused = doc(&tm(&scratch, &repo, &args));
    assert_eq!(refused["error"], "workspace_not_empty", "{refused}");
    assert!(refused["missing"].as_u64() > Some(0), "{refused}");
    assert_eq!(refused["fix"], "tm import --records FILE");
}

/// The store crate's copy of this repo's `bd export`.
fn beads_export() -> String {
    format!(
        "{}/../tm-store/tests/fixtures/beads.jsonl",
        env!("CARGO_MANIFEST_DIR")
    )
}

#[test]
fn a_beads_export_lands_in_the_mapped_project_with_bd_readys_queue() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let file = beads_export();

    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--from", "beads", &file, "--dry-run"],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(doc(&out)["data"]["created"], 16);
    assert_eq!(
        text(&tm(&scratch, &repo, &["ready"]).stdout),
        "nothing is ready\n"
    );

    let out = tm(&scratch, &repo, &["import", "--from", "beads", &file]);
    assert!(out.status.success(), "{out:?}");
    let printed = text(&out.stdout);
    assert!(
        printed.starts_with("imported 16 records: 16 created, 0 updated, 0 unchanged"),
        "{printed}"
    );
    assert!(
        printed.contains(
            "not kept: dependency created_at (35), dependency created_by (35), started_at (7)"
        ),
        "{printed}"
    );

    let out = tm(&scratch, &repo, &["--json", "ready"]);
    let keys: Vec<Value> = doc(&out)["data"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["key"].clone())
        .collect();
    let mut keys: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["TM-1", "TM-10", "TM-11", "TM-12", "TM-13", "TM-14"]);

    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--from", "beads", &file],
    );
    assert_eq!(doc(&out)["data"]["unchanged"], 16, "{out:?}");
}

/// A Trekker database in `repo`: an epic, and a task under it with seven
/// comments, `CMT-1` the oldest.
fn trekker_db(repo: &Path) -> String {
    let db = repo.join(".trekker/trekker.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE epics (id TEXT, title TEXT, description TEXT, status TEXT,
           priority INTEGER, created_at INTEGER, updated_at INTEGER, rank TEXT);
         CREATE TABLE tasks (id TEXT, epic_id TEXT, parent_task_id TEXT, title TEXT,
           description TEXT, priority INTEGER, status TEXT, tags TEXT,
           created_at INTEGER, updated_at INTEGER, rank TEXT);
         CREATE TABLE comments (id TEXT, task_id TEXT, author TEXT, content TEXT,
           created_at INTEGER, updated_at INTEGER);
         CREATE TABLE dependencies (id TEXT, task_id TEXT, depends_on_id TEXT);
         INSERT INTO epics VALUES ('EPIC-1', 'Core', NULL, 'todo', 2, 1774665800,
           1774665800, 'a0');
         INSERT INTO tasks VALUES ('TREK-1', 'EPIC-1', NULL, 'Render', NULL, 1, 'todo',
           'feature', 1774665835, 1774665835, NULL);",
    )
    .unwrap();
    for n in 1..=7 {
        conn.execute(
            "INSERT INTO comments VALUES (?1, 'TREK-1', 'jace', ?2, ?3, ?3)",
            rusqlite::params![format!("CMT-{n}"), format!("note {n}"), 1_774_667_000 + n],
        )
        .unwrap();
    }
    db.to_str().unwrap().to_owned()
}

#[test]
fn trekker_ids_name_their_issue_and_comment_after_the_import() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let file = trekker_db(&repo);
    let out = tm(&scratch, &repo, &["import", "--from", "trekker", &file]);
    assert!(out.status.success(), "{out:?}");

    for (reference, key) in [("TREK-1", "TM-2"), ("trek-1", "TM-2"), ("EPIC-1", "TM-1")] {
        let out = tm(&scratch, &repo, &["--json", "show", reference]);
        assert_eq!(doc(&out)["data"]["key"], key, "{reference}: {out:?}");
    }
    let out = tm(&scratch, &repo, &["show", "CMT-1"]);
    let shown = text(&out.stdout);
    assert!(shown.starts_with("TM-2  Render\n"), "{shown}");
    assert!(
        shown.contains(" [CMT-1]:\n  note 1\n"),
        "the oldest comment is kept for being named: {shown}"
    );
    let out = tm(&scratch, &repo, &["show", "TREK-1"]);
    assert!(!text(&out.stdout).contains("[CMT-1]"), "{out:?}");

    let out = tm(
        &scratch,
        &repo,
        &["--json", "move", "TREK-1", "in_progress"],
    );
    assert_eq!(
        doc(&out)["data"]["fields"]["status"],
        "in_progress",
        "{out:?}"
    );
    let out = tm(
        &scratch,
        &repo,
        &["comment", "TREK-1", "--edit", "cmt-2", "note 2, fixed"],
    );
    assert!(
        text(&out.stdout).starts_with("edited comment CMT-2 on TM-2\n"),
        "{out:?}"
    );
    let out = tm(
        &scratch,
        &repo,
        &["--json", "show", "CMT-2", "--comments", "1"],
    );
    let comments = doc(&out)["data"]["comments"].clone();
    let edited = comments
        .as_array()
        .unwrap()
        .iter()
        .find(|comment| comment["source"] == "trekker:TREK-1#CMT-2")
        .cloned();
    assert_eq!(
        edited.map(|comment| comment["body"].clone()),
        Some(json!("note 2, fixed")),
        "kept in JSON too"
    );

    let out = tm(&scratch, &repo, &["--json", "move", "CMT-1", "done"]);
    let refused = doc(&out);
    assert_eq!(refused["error"], "not_found", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("tm show CMT-1"),
        "{refused}"
    );
    let out = tm(
        &scratch,
        &repo,
        &["--json", "comment", "TM-1", "--edit", "CMT-2", "x"],
    );
    assert_eq!(doc(&out)["error"], "not_found", "{out:?}");

    // An imported id that reads as a Key loses to it, and one imported twice
    // names nothing.
    let records = repo.join("records.jsonl");
    let record = |source: &str| {
        json!({"_type": "issue", "source": source, "project": "TM", "type": "task",
            "title": source, "status": "todo"})
        .to_string()
    };
    let lines = [record("x:TM-1"), record("y:TWICE-9"), record("z:TWICE-9")];
    fs::write(&records, lines.join("\n")).unwrap();
    let records = records.to_str().unwrap();
    let out = tm(&scratch, &repo, &["import", "--records", records]);
    assert!(out.status.success(), "{out:?}");
    let out = tm(&scratch, &repo, &["--json", "show", "TM-1"]);
    assert_eq!(doc(&out)["data"]["fields"]["title"], "Core", "{out:?}");
    let out = tm(&scratch, &repo, &["--json", "show", "twice-9"]);
    let twice = doc(&out);
    assert_eq!(twice["error"], "invalid_value", "{twice}");
    assert_eq!(
        twice["matches"].as_array().map(Vec::len),
        Some(2),
        "{twice}"
    );
}

#[test]
fn a_trekker_database_is_read_where_it_lies_and_not_from_stdin() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let file = trekker_db(&repo);
    let file = file.as_str();

    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--from", "trekker", "-"],
    );
    assert_eq!(doc(&out)["error"], "invalid_value", "{out:?}");
    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--from", "trekker", file, "--dry-run"],
    );
    assert_eq!(doc(&out)["data"]["created"], 2, "{out:?}");

    let out = tm(&scratch, &repo, &["import", "--from", "trekker", file]);
    let printed = text(&out.stdout);
    assert!(
        printed.starts_with("imported 2 records: 2 created, 0 updated, 0 unchanged"),
        "{printed}"
    );
    assert!(printed.contains("not kept: rank (1)\n"), "{printed}");
    let out = tm(&scratch, &repo, &["--json", "show", "TM-2"]);
    assert_eq!(doc(&out)["data"]["parent"]["key"], "TM-1", "{out:?}");
}

#[test]
fn a_beads_import_files_into_the_project_its_directory_maps_to() {
    let scratch = Scratch::new();
    let (repo, mut store, _) = initialized(&scratch);
    store
        .create_project(&Actor::human("jace"), "TUI", "Terminal UI")
        .unwrap();
    let path = repo.join(".config/tm.toml");
    let mut file = RepoFile::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    for (prefix, project) in [("crates/tui", "TUI"), ("crates/gone", "GONE")] {
        file.paths.push(PathProject {
            prefix: prefix.into(),
            project: project.into(),
        });
        fs::create_dir_all(repo.join(prefix)).unwrap();
    }
    fs::write(&path, file.render()).unwrap();
    let beads = scratch.0.join("beads.jsonl");
    fs::write(&beads, r#"{"id":"b-1","title":"one"}"#).unwrap();
    let beads = beads.to_str().unwrap();

    for dry_run in [true, false] {
        let mut args = vec!["--json", "import", "--from", "beads", beads];
        if dry_run {
            args.push("--dry-run");
        }
        let out = tm(&scratch, &repo.join("crates/gone"), &args);
        let refused = doc(&out);
        assert_eq!(
            (&refused["error"], &refused["reference"]),
            (&json!("not_found"), &json!("GONE")),
            "{refused}"
        );
    }

    let out = tm(
        &scratch,
        &repo.join("crates/tui"),
        &["import", "--from", "beads", beads],
    );
    assert!(out.status.success(), "{out:?}");
    let out = tm(&scratch, &repo, &["--json", "show", "TUI-1"]);
    assert_eq!(doc(&out)["data"]["fields"]["title"], "one", "{out:?}");
}

#[test]
fn what_a_beads_import_does_not_keep_prints_escaped() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let beads = scratch.0.join("beads.jsonl");
    let bead = json!({"id": "b-1", "title": "one", "x\u{1b}[31mevil": "y"});
    fs::write(&beads, bead.to_string()).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["import", "--from", "beads", beads.to_str().unwrap()],
    );
    let printed = text(&out.stdout);
    assert!(printed.contains("not kept: x"), "{printed}");
    assert!(!printed.contains('\u{1b}'), "{printed:?}");
}

#[test]
fn from_and_records_together_is_a_usage_error() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let out = tm(
        &scratch,
        &repo,
        &["import", "--records", "--from", "beads", &beads_export()],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
fn a_records_dry_run_leaves_the_store_unopened_and_output_escaped() {
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch);
    let store = fs::read_dir(scratch.home().join("workspaces"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("store.db");
    rusqlite::Connection::open(&store)
        .unwrap()
        .execute_batch("PRAGMA user_version = 0")
        .unwrap();

    // A label tm never held, carrying a terminal escape, on an Issue of
    // this Workspace: a conflict the summary prints.
    let mut lines: Vec<Value> = text(&fs::read(&file).unwrap())
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let issue = lines
        .iter_mut()
        .find(|line| line["_type"] == "issue")
        .unwrap();
    issue["labels"] = serde_json::json!(["x\u{1b}[2J"]);
    let crafted = scratch.0.join("crafted.jsonl");
    let joined: Vec<String> = lines.iter().map(Value::to_string).collect();
    fs::write(&crafted, joined.join("\n")).unwrap();

    let out = tm(
        &scratch,
        &repo,
        &[
            "import",
            "--records",
            crafted.to_str().unwrap(),
            "--dry-run",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let printed = text(&out.stdout);
    assert!(printed.contains("conflict: tm:"), "{printed}");
    assert!(!printed.contains('\u{1b}'), "{printed:?}");
    let version: i64 = rusqlite::Connection::open(&store)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        version, 0,
        "the dry run opened the real store, which rebuilt it"
    );
}

#[test]
fn a_repo_mapped_to_another_workspace_or_a_damaged_file_is_refused() {
    let scratch = Scratch::new();
    let (_, file) = exported(&scratch);
    let other = Scratch::new();
    let (repo, _store, _) = initialized(&other);
    let file = file.to_str().unwrap();

    let out = tm(&other, &repo, &["--json", "import", file]);
    assert_eq!(doc(&out)["error"], "workspace_mismatch", "{out:?}");
    assert_eq!(doc(&out)["fix"], "tm import --records FILE");
    assert_eq!(out.status.code(), Some(1));

    let damaged = other.0.join("damaged.jsonl");
    let mut lines: Vec<String> = text(&fs::read(file).unwrap())
        .lines()
        .map(str::to_owned)
        .collect();
    lines[1] = "{not json".into();
    fs::write(&damaged, lines.join("\n")).unwrap();
    let out = tm(
        &other,
        &repo,
        &["--json", "import", damaged.to_str().unwrap()],
    );
    assert_eq!(doc(&out)["error"], "invalid_export", "{out:?}");
    assert_eq!(doc(&out)["line"], 2);
    assert_eq!(
        doc(&out)["message"],
        "line 2 of the file: the line is not JSON, at column 2"
    );
}

#[test]
fn a_records_import_reports_each_short_list() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let lines = [
        serde_json::json!({"_type": "project", "key": "TM", "name": "tm", "shortlists": [
            {"source": "x:docs", "name": "docs", "actors": ["jace"], "size": 1}
        ]}),
        serde_json::json!({"_type": "issue", "source": "x:1", "project": "TM", "type": "task",
            "title": "one", "status": "todo", "reporter": "jace",
            "shortlist": {"source": "x:docs", "name": "docs", "position": 1}}),
        serde_json::json!({"_type": "issue", "source": "x:2", "project": "TM", "type": "epic",
            "title": "two", "status": "todo", "reporter": "jace",
            "shortlist": {"source": "x:docs", "name": "docs", "position": 2}}),
    ];
    let file = scratch.0.join("lists.jsonl");
    let body: Vec<String> = lines.iter().map(Value::to_string).collect();
    fs::write(&file, body.join("\n")).unwrap();
    let file = file.to_str().unwrap();

    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--records", file, "--dry-run"],
    );
    let list = &doc(&out)["data"]["shortlists"][0];
    assert_eq!(list["created"], true, "{out:?}");
    let none = serde_json::json!([]);
    assert_eq!(list["batches"], none, "a dry run's batches do not exist");
    let out = tm(&scratch, &repo, &["import", "--records", file, "--dry-run"]);
    let printed = text(&out.stdout);
    let would = "would create Short-list docs (x:docs): would place 2, take off 0, hold 2 of 1";
    assert!(printed.contains(would), "{printed}");

    let out = tm(&scratch, &repo, &["import", "--records", file]);
    let printed = text(&out.stdout);
    for line in [
        "created Short-list docs (x:docs): 2 placed, 0 taken off, 2 of 1, over size",
        "Short-list docs: tm next passes over TM-2 [epic]",
    ] {
        assert!(printed.contains(line), "{printed}");
    }
    assert!(!printed.contains("Short-list docs: set"), "{printed}");
    // The create; the place batch is named by its records.
    let undo = |line: &&str| line.starts_with("x:docs: undo with tm undo");
    assert_eq!(printed.lines().filter(undo).count(), 1, "{printed}");
}

/// The refusals a restore meets name `--records`, which brings the Issues
/// into this repo's Workspace, once.
#[test]
fn records_bring_an_export_into_a_workspace_a_restore_refuses() {
    let scratch = Scratch::new();
    let (_, file) = exported(&scratch);
    let other = Scratch::new();
    let (repo, _store, _) = initialized(&other);
    let file = file.to_str().unwrap();

    let out = tm(
        &other,
        &repo,
        &["--json", "import", "--records", file, "--dry-run"],
    );
    assert_eq!(doc(&out)["data"]["created"], 2, "{out:?}");
    assert_eq!(doc(&out)["data"]["dry_run"], true);
    assert_eq!(
        doc(&out)["data"]["records"][0]["batches"],
        serde_json::json!([]),
        "a dry run's batches do not exist"
    );
    let listed = |out: &Output| doc(out)["data"]["issues"].as_array().unwrap().len();
    assert_eq!(
        listed(&tm(&other, &repo, &["--json", "list"])),
        0,
        "a dry run writes nothing"
    );

    let out = tm(&other, &repo, &["--json", "import", "--records", file]);
    let imported = doc(&out);
    assert_eq!(imported["data"]["created"], 2, "{out:?}");
    let batch = imported["data"]["records"][0]["batches"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let out = tm(&other, &repo, &["--json", "undo", &batch, "--dry-run"]);
    assert!(
        out.status.success(),
        "a named undo takes an import batch: {out:?}"
    );
    assert!(
        imported["warnings"][0]
            .as_str()
            .unwrap()
            .contains("not its history"),
        "{imported}"
    );
    let shown = doc(&tm(&other, &repo, &["--json", "show", "TM-1"]));
    assert_eq!(shown["data"]["fields"]["title"], "first", "{shown}");
    assert_eq!(shown["data"]["links"][0]["other"]["key"], "TM-2");

    let out = tm(&other, &repo, &["import", "--records", file]);
    assert!(
        text(&out.stdout).starts_with("imported 2 records: 0 created, 0 updated, 2 unchanged"),
        "{out:?}"
    );

    let out = tm(&other, &repo, &["--json", "import", file]);
    assert_eq!(doc(&out)["error"], "workspace_mismatch");
    let mut newer: Vec<Value> = text(&fs::read(file).unwrap())
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    newer[0]["op_format"] = serde_json::json!(99);
    let newer_file = other.0.join("newer.jsonl");
    let lines: Vec<String> = newer.iter().map(Value::to_string).collect();
    fs::write(&newer_file, lines.join("\n")).unwrap();
    let elsewhere = other.0.join("outside");
    fs::create_dir_all(&elsewhere).unwrap();
    let out = tm(
        &other,
        &elsewhere,
        &["--json", "import", newer_file.to_str().unwrap()],
    );
    assert_eq!(doc(&out)["error"], "export_format_changed", "{out:?}");
    assert_eq!(doc(&out)["fix"], "tm import --records FILE");
}

#[test]
fn a_refused_records_file_says_what_stays_and_prints_escaped() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let record = |source: &str, parent: Option<&str>| {
        let mut record = serde_json::json!({
            "_type": "issue", "source": source, "project": "TM", "type": "task",
            "title": "t", "status": "todo",
        });
        if let Some(parent) = parent {
            record["parent"] = serde_json::json!(parent);
        }
        record.to_string()
    };
    let write = |name: &str, lines: &[String]| {
        let path = scratch.0.join(name);
        fs::write(&path, lines.join("\n")).unwrap();
        path.to_str().unwrap().to_owned()
    };

    let missing = write(
        "missing.jsonl",
        &[record("b:1", None), record("b:2", Some("b:none"))],
    );
    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--records", &missing, "--dry-run"],
    );
    assert_eq!(doc(&out)["written"], serde_json::json!([]), "{out:?}");
    assert!(
        doc(&out)["message"]
            .as_str()
            .unwrap()
            .contains("nothing was written"),
        "a dry run's copy is gone: {out:?}"
    );

    let escaped = "b:\u{1b}[2J";
    let twice = write(
        "twice.jsonl",
        &[record(escaped, None), record(escaped, None)],
    );
    let out = tm(&scratch, &repo, &["import", "--records", &twice]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!text(&out.stderr).contains('\u{1b}'), "{out:?}");
}

#[test]
fn a_refused_import_names_the_issues_it_created_by_their_records() {
    let scratch = Scratch::new();
    let (repo, _store, _) = initialized(&scratch);
    let record = |source: &str, parent: &str| {
        json!({
            "_type": "issue", "source": source, "project": "TM", "type": "task",
            "title": "t", "status": "todo", "parent": parent,
        })
        .to_string()
    };
    let cycle = scratch.0.join("cycle.jsonl");
    fs::write(
        &cycle,
        [record("b:1", "b:2"), record("b:2", "b:1")].join("\n"),
    )
    .unwrap();
    let cycle = cycle.to_str().unwrap();

    // A dry run's copy gives out Keys that name nothing once it is gone.
    let dry = tm(
        &scratch,
        &repo,
        &["--json", "import", "--records", cycle, "--dry-run"],
    );
    let refused = doc(&dry);
    assert_eq!(refused["error"], "cycle", "{refused}");
    assert_eq!(refused["keys"], json!([null, null, null]));
    assert_eq!(refused["sources"], json!(["b:2", "b:1", "b:2"]));
    let message = refused["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            "line 2 of the import, b:2: parent would close a cycle: b:2 -> b:1 -> b:2;"
        ),
        "{message}"
    );
    let shown = tm(&scratch, &repo, &["show", "TM-1"]);
    assert!(!shown.status.success(), "{shown:?}");

    // The import itself names them the same way, though their Keys stay.
    let ran = tm(&scratch, &repo, &["--json", "import", "--records", cycle]);
    assert_eq!(doc(&ran)["sources"], refused["sources"], "{ran:?}");
    let shown = tm(&scratch, &repo, &["show", "TM-1"]);
    assert!(shown.status.success(), "{shown:?}");

    let untitled = scratch.0.join("untitled.jsonl");
    let record = json!({
        "_type": "issue", "source": "b:3", "project": "TM", "type": "task", "status": "todo",
    });
    fs::write(&untitled, record.to_string()).unwrap();
    let out = tm(
        &scratch,
        &repo,
        &["--json", "import", "--records", untitled.to_str().unwrap()],
    );
    let refused = doc(&out);
    assert_eq!(refused["error"], "missing_fields", "{refused}");
    assert_eq!(refused["key"], Value::Null);
    assert_eq!(refused["source"], "b:3");
}

#[test]
fn outside_a_repo_import_makes_the_workspace_and_rebuild_replays_it() {
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch);
    let home = scratch.0.join("other-home");
    let outside = scratch.0.join("elsewhere");
    fs::create_dir_all(&outside).unwrap();

    let out = elsewhere(
        &scratch,
        &home,
        &outside,
        &["--json", "import", file.to_str().unwrap()],
    );
    assert_eq!(doc(&out)["data"]["created"], true, "{out:?}");

    let out = elsewhere(&scratch, &home, &repo, &["--json", "rebuild"]);
    let rebuilt = doc(&out);
    assert_eq!(rebuilt["data"]["unapplied"], 0, "{out:?}");
    assert!(rebuilt["data"]["ops"].as_i64().unwrap() > 0);
}

#[test]
fn a_dry_run_leaves_an_existing_store_as_it_was() {
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch);
    let home = scratch.0.join("other-home");
    let file = file.to_str().unwrap();
    let out = elsewhere(&scratch, &home, &repo, &["--json", "import", file]);
    let workspace = doc(&out)["data"]["workspace"].as_str().unwrap().to_owned();
    let store = home.join("workspaces").join(&workspace).join("store.db");
    let version = || -> i64 {
        rusqlite::Connection::open(&store)
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    };
    rusqlite::Connection::open(&store)
        .unwrap()
        .execute_batch("PRAGMA user_version = 0")
        .unwrap();
    let data = || fs::read(&store).unwrap();
    let before = data();

    let out = elsewhere(
        &scratch,
        &home,
        &repo,
        &["--json", "import", file, "--dry-run"],
    );
    assert_eq!(doc(&out)["data"]["already_held"], true, "{out:?}");
    assert!(data() == before, "the store's data is not written");
    assert_eq!(
        version(),
        0,
        "opening the copy, not the store, ran the rebuild"
    );
    let leftovers: Vec<_> = fs::read_dir(home.join("workspaces"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, [std::ffi::OsString::from(&workspace)]);
}

#[test]
fn a_workspace_directory_another_process_made_is_left_alone() {
    let scratch = Scratch::new();
    let (repo, file) = exported(&scratch);
    let home = scratch.0.join("other-home");
    let first = elsewhere(
        &scratch,
        &home,
        &repo,
        &["--json", "import", file.to_str().unwrap(), "--dry-run"],
    );
    let workspace = doc(&first)["data"]["workspace"]
        .as_str()
        .unwrap()
        .to_owned();
    let claimed = home.join("workspaces").join(&workspace);
    fs::create_dir_all(&claimed).unwrap();

    let out = elsewhere(
        &scratch,
        &home,
        &repo,
        &["--json", "import", file.to_str().unwrap()],
    );
    assert_eq!(doc(&out)["error"], "incomplete_workspace", "{out:?}");
    let out = elsewhere(
        &scratch,
        &home,
        &repo,
        &["--json", "import", file.to_str().unwrap(), "--dry-run"],
    );
    assert_eq!(doc(&out)["error"], "incomplete_workspace", "{out:?}");
    assert_eq!(
        fs::read_dir(&claimed).unwrap().count(),
        0,
        "nothing moved in"
    );
}

#[test]
fn an_export_that_cannot_be_written_fails() {
    let scratch = Scratch::new();
    let (repo, _) = exported(&scratch);
    // More than the 8 KiB write buffer, so the failure meets a write, not
    // only the final flush.
    for n in 0..12 {
        let title = format!("filler {n}");
        tm(
            &scratch,
            &repo,
            &["create", "--type", "task", "--title", &title],
        );
    }
    let out = tm_command()
        .args(["export"])
        .current_dir(&repo)
        .env("TM_HOME", scratch.home())
        .env("TM_ACTOR", "jace")
        .env("GIT_CONFIG_GLOBAL", scratch.git_config())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(fs::File::open("/dev/null").unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(text(&out.stderr).contains("stdout"), "{out:?}");
}

#[test]
fn export_is_jsonl_in_either_mode() {
    let scratch = Scratch::new();
    let (repo, _) = exported(&scratch);
    let out = tm(&scratch, &repo, &["--json", "export"]);
    assert!(out.status.success(), "{out:?}");
    let first: Value = serde_json::from_str(text(&out.stdout).lines().next().unwrap()).unwrap();
    assert_eq!(first["_type"], "header");
    assert_eq!(text(&out.stderr), "");
}

/// A records import brings a Finding with the Issue it is on, says how many
/// it added or kept, and names a state it did not overwrite.
#[test]
fn records_bring_findings_and_say_what_became_of_them() {
    let scratch = Scratch::new();
    let (from, _) = exported(&scratch);
    fs::create_dir_all(from.join("src")).unwrap();
    fs::write(from.join("src/a.rs"), "one\n").unwrap();
    let add = [
        "finding",
        "add",
        "reads it twice",
        "--at",
        "src/a.rs",
        "--issue",
        "TM-2",
    ];
    let out = tm(&scratch, &from, &add);
    assert!(out.status.success(), "{out:?}");
    let out = tm(&scratch, &from, &["export"]);
    let file = scratch.0.join("findings.jsonl");
    fs::write(&file, &out.stdout).unwrap();
    let file = file.to_str().unwrap();

    let other = Scratch::new();
    let (repo, _store, _) = initialized(&other);
    let out = tm(
        &other,
        &repo,
        &["--json", "import", "--records", file, "--dry-run"],
    );
    assert_eq!(
        doc(&out)["data"]["findings"][0]["batches"],
        serde_json::json!([]),
        "a dry run's batches do not exist"
    );
    let out = tm(&other, &repo, &["import", "--records", file]);
    let said = text(&out.stdout);
    assert!(
        said.contains("Findings: 1 added, 0 updated, 0 unchanged\n"),
        "{said}"
    );
    let shown = doc(&tm(&other, &repo, &["--json", "show", "TM-2"]));
    let finding = &shown["data"]["findings"][0];
    assert_eq!(finding["text"], "reads it twice", "{shown}");

    let id = finding["id"].as_str().unwrap();
    assert!(said.contains(": undo with tm undo "), "{said}");
    let out = tm(&other, &repo, &["finding", "fix", id]);
    assert!(out.status.success(), "{out:?}");
    let mut changed = fs::read_to_string(file).unwrap();
    let open = r#""state":{"state":"open"}"#;
    assert!(changed.contains(open), "{changed}");
    changed = changed.replace(open, r#""state":{"state":"accepted","reason":"meant"}"#);
    fs::write(file, changed).unwrap();
    let said = text(&tm(&other, &repo, &["import", "--records", file]).stdout);
    assert!(
        said.contains("Findings: 0 added, 0 updated, 1 unchanged\nconflict: tm:"),
        "{said}"
    );
}
