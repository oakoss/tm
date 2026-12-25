//! Record import: `issue` records written as ordinary writes, and a re-import
//! compared three ways (ADR 0013).

use serde_json::{Value, json};
use tm_core::Change;
use tm_store::{Place, RecordsImported, Store, StoreError};
use uuid::Uuid;

use tm_core::Hlc;
use tm_core::scheme::{Field, FieldType};

use crate::support::{
    self, IMPORT_START, ManualClock, PROJECT, TempDir, draft, field, insert_acked, jace, meanwhile,
    new_issue, open, remote_op, set_field, unpassed,
};

const WORKSPACE: Uuid = Uuid::from_u128(0x0190_a000_0000_7000_8000_0000_0000_0002);

fn store(dir: &TempDir, clock: &ManualClock) -> Store {
    let mut store = open(&dir.db(), clock);
    store.set_workspace_id(WORKSPACE).unwrap();
    store
}

fn file(lines: &[Value]) -> Vec<u8> {
    lines
        .iter()
        .flat_map(|line| {
            let mut bytes = serde_json::to_vec(line).unwrap();
            bytes.push(b'\n');
            bytes
        })
        .collect()
}

fn import(store: &mut Store, lines: &[Value]) -> Result<RecordsImported, StoreError> {
    store.import_records(&mut file(lines).as_slice(), &jace())
}

fn ops(store: &Store) -> i64 {
    store
        .connection()
        .query_row("SELECT count(*) FROM ops", [], |row| row.get(0))
        .unwrap()
}

/// Two beads Issues as an adapter writes them: a child with labels, a
/// comment by an Agent and a blocking Link to its parent.
fn records() -> Vec<Value> {
    vec![
        json!({
            "_type": "issue", "source": "beads:a.1", "project": "CPL", "type": "task",
            "title": "child", "status": "in_progress", "priority": "high",
            "assignee": "ana", "reporter": "ana", "labels": ["Backend", "cli"],
            "parent": "beads:a", "links": [{"type": "blocks", "target": "beads:a"}],
            "comments": [
                {"id": "c1", "actor": "claude", "on_behalf_of": "ana", "body": "first",
                 "at": "2026-01-02T00:00:00Z"},
            ],
            "created": "2026-01-01T00:00:00Z", "updated": "2026-01-03T00:00:00Z",
        }),
        json!({
            "_type": "issue", "source": "beads:a", "project": "CPL", "type": "epic",
            "title": "parent", "status": "todo", "reporter": "ana",
            "created": "2026-01-01T00:00:00Z",
        }),
    ]
}

/// The Issue an outcome names, by its source.
fn issue(imported: &RecordsImported, source: &str) -> Uuid {
    imported
        .records
        .iter()
        .find(|record| record.source == source)
        .unwrap()
        .issue
}

#[test]
fn records_become_issues_with_their_source_times_and_people() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let imported = import(&mut store, &records()).unwrap();
    assert!(imported.records.iter().all(|record| record.created));
    let (child, parent) = (issue(&imported, "beads:a.1"), issue(&imported, "beads:a"));

    let view = store.issue(child).unwrap().unwrap();
    for (name, value) in [
        ("title", json!("child")),
        ("status", json!("in_progress")),
        ("priority", json!("high")),
        ("assignee", json!("ana")),
        ("reporter", json!("ana")),
        ("parent", json!(parent.to_string())),
        ("created", json!(1_767_225_600_000_i64)),
        ("updated", json!(1_767_398_400_000_i64)),
    ] {
        assert_eq!(view.fields.get(name), Some(&value), "{name}");
    }
    let labels: Vec<&String> = view.sets["labels"].values().collect();
    assert_eq!(labels, ["Backend", "cli"]);
    assert_eq!(view.key.as_deref(), Some("CPL-1"));
    let links = store.links(child).unwrap();
    assert_eq!(
        (links[0].link_type.as_str(), links[0].other),
        ("blocks", parent)
    );
    let comments = store.comments(child).unwrap();
    assert_eq!(
        (
            comments[0].actor.as_str(),
            comments[0].on_behalf_of.as_deref(),
            comments[0].utc_ms
        ),
        ("claude", Some("ana"), 1_767_312_000_000)
    );

    let unsourced: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM ops WHERE issue_id = ?1 AND source IS NULL",
            [child.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(unsourced, 0, "every write names its source");
    assert_eq!(
        store.undo_candidates("jace", 10).unwrap(),
        Vec::<Uuid>::new()
    );
    assert_eq!(
        store.undo_candidates("ana", 10).unwrap(),
        Vec::<Uuid>::new()
    );
}

#[test]
fn importing_a_file_twice_writes_nothing_the_second_time() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    import(&mut store, &records()).unwrap();
    let before = ops(&store);
    let again = import(&mut store, &records()).unwrap();
    assert_eq!(ops(&store), before);
    for record in &again.records {
        assert!(!record.created, "{record:?}");
        assert!(record.written.is_empty(), "{record:?}");
        assert!(record.conflicts.is_empty(), "{record:?}");
    }
}

#[test]
fn a_reimport_is_refused_when_its_issue_changes_before_the_write() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_900_000_000_000);
    let mut store = store(&dir, &clock);
    let child = issue(&import(&mut store, &records()).unwrap(), "beads:a.1");
    let mut renamed = records();
    renamed[0]["title"] = json!("renamed");
    meanwhile((&dir.db(), &clock), IMPORT_START, move |other| {
        let edit = draft(child, set_field("title", json!("edited in tm")));
        unpassed(other.append(edit).unwrap());
    });
    let err = import(&mut store, &renamed).unwrap_err();
    assert_changed(&err, child);
}

#[test]
fn a_reimported_parent_is_refused_when_it_changes_before_the_write() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_900_000_000_000);
    let mut store = store(&dir, &clock);
    let child = issue(&import(&mut store, &records()).unwrap(), "beads:a.1");
    let elsewhere = new_issue(&mut store);
    let mut orphaned = records();
    orphaned[0].as_object_mut().unwrap().remove("parent");
    meanwhile((&dir.db(), &clock), IMPORT_START, move |other| {
        let moved = draft(child, set_field("parent", json!(elsewhere.to_string())));
        unpassed(other.append(moved).unwrap());
    });
    let err = import(&mut store, &orphaned).unwrap_err();
    assert_changed(&err, child);
}

#[test]
fn an_issue_reference_reaches_a_later_line_and_round_trips() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_900_000_000_000);
    let mut store = store(&dir, &clock);
    let mut lines = records();
    lines[0]["fields"] = json!({"found_in": "beads:a"});
    let imported = import(&mut store, &lines).unwrap();
    let (child, parent) = (issue(&imported, "beads:a.1"), issue(&imported, "beads:a"));
    assert_eq!(
        field(&store, child, "found_in"),
        Some(json!(parent.to_string()))
    );
    let again = import(&mut store, &lines).unwrap();
    for record in &again.records {
        assert!(record.batches.is_empty(), "{record:?}");
        assert!(record.conflicts.is_empty(), "{record:?}");
    }

    let mut exported = Vec::new();
    store.export(&mut exported, 1).unwrap();
    let line = String::from_utf8(exported.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["source"] == format!("tm:{child}"))
        .unwrap();
    assert_eq!(line["fields"]["found_in"], json!(format!("tm:{parent}")));
    let other = TempDir::new();
    let mut elsewhere = open(&other.db(), &clock);
    elsewhere.set_workspace_id(Uuid::now_v7()).unwrap();
    let copied = elsewhere
        .import_records(&mut exported.as_slice(), &jace())
        .unwrap();
    let here = |id: Uuid| issue(&copied, &format!("tm:{id}"));
    assert_eq!(
        field(&elsewhere, here(child), "found_in"),
        Some(json!(here(parent).to_string()))
    );

    lines[0]["fields"] = json!({});
    let dropped = import(&mut store, &lines).unwrap();
    assert_eq!(issue(&dropped, "beads:a.1"), child);
    assert_eq!(field(&store, child, "found_in"), None);
}

#[test]
fn a_snooze_that_still_holds_round_trips_and_one_activity_ended_does_not() {
    const UNTIL: &str = "2031-01-01T00:00:00Z";
    let dir = TempDir::new();
    let clock = ManualClock::at(1_900_000_000_000);
    let mut store = store(&dir, &clock);
    let [timed, active, ended] = [(); 3].map(|()| new_issue(&mut store));
    store.link(&jace(), "blocks", active, timed).unwrap();
    let (list, _) = store
        .create_shortlist(&jace(), PROJECT, "docs", &["codex".to_owned()], None)
        .unwrap();
    store
        .shortlist_add(&jace(), list, &[active], Place::End)
        .unwrap();
    let mut write = |issue, change| {
        clock.advance(1_000);
        unpassed(store.append(draft(issue, change)).unwrap());
    };
    let comment = || Change::Comment { body: "c".into() };
    write(active, comment());
    write(timed, set_field("snooze", json!(UNTIL)));
    write(timed, comment());
    write(active, set_field("snooze", json!("activity")));
    write(ended, set_field("snooze", json!("activity")));
    write(ended, comment());

    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    let before = ops(&store);
    let own = store.import_records(&mut out.as_slice(), &jace()).unwrap();
    assert_eq!(ops(&store), before, "its own export writes nothing");
    assert!(own.records.iter().all(|record| record.conflicts.is_empty()));

    let other = TempDir::new();
    clock.advance(5_000);
    let mut elsewhere = open(&other.db(), &clock);
    elsewhere.set_workspace_id(Uuid::now_v7()).unwrap();
    let copied = elsewhere
        .import_records(&mut out.as_slice(), &jace())
        .unwrap();
    let held = |issue: Uuid| {
        let here = self::issue(&copied, &format!("tm:{issue}"));
        let view = elsewhere.issue(here).unwrap().unwrap();
        let snooze = view.snoozed(elsewhere.utc_ms().unwrap());
        snooze.map(|snooze| snooze.to_string())
    };
    assert_eq!(held(timed).as_deref(), Some(UNTIL));
    assert_eq!(held(active).as_deref(), Some("activity"));
    assert_eq!(held(ended), None);
}

/// An import's own writes do not end an unchanged `activity`; a person's
/// comment before the import does.
#[test]
fn a_reimport_ends_no_snooze_its_record_still_gives() {
    for commented in [false, true] {
        let dir = TempDir::new();
        let clock = ManualClock::at(1_900_000_000_000);
        let mut store = store(&dir, &clock);
        let mut lines = vec![records()[1].clone()];
        lines[0]["snooze"] = json!("activity");
        let issue = import(&mut store, &lines).unwrap().records[0].issue;
        clock.advance(1_000);
        if commented {
            let comment = Change::Comment { body: "c".into() };
            unpassed(store.append(draft(issue, comment)).unwrap());
        }
        lines[0]["title"] = json!("renamed at the source");
        lines[0]["checks"] = json!([{"id": "k1", "text": "t", "done": true}]);
        let outcome = import(&mut store, &lines).unwrap();
        assert_eq!(outcome.records[0].conflicts, []);
        let view = store.issue(issue).unwrap().unwrap();
        let held = view.snoozed(store.utc_ms().unwrap()).is_some();
        assert_eq!(held, !commented);

        let before = ops(&store);
        import(&mut store, &lines).unwrap();
        assert_eq!(ops(&store), before, "a third import has nothing to write");
    }
}

/// The rename is activity, written before the snooze is compared.
#[test]
fn a_rename_beside_it_changes_no_snoozes_comparison() {
    const T1: &str = "2031-01-01T00:00:00Z";
    const T2: &str = "2032-01-01T00:00:00Z";
    const T3: &str = "2033-01-01T00:00:00Z";
    let snooze = |value: &str| Some(("snooze", value.to_owned()));
    let start = || Some(("status", "in_progress".to_owned()));
    // The source's snooze, what tm changed, the source's next snooze, the
    // snooze tm ends with, and how many conflicts say so.
    for (first, tm, next, kept, conflicts) in [
        (T1, snooze("activity"), Some(T1), Some("activity"), 0),
        (T1, snooze("activity"), Some(T2), Some("activity"), 1),
        (T1, snooze(T3), Some(T1), Some(T3), 0),
        (T1, start(), Some(T1), None, 0),
        (T1, start(), None, None, 0),
        ("activity", None, Some(T1), Some(T1), 0),
        ("activity", None, None, None, 0),
    ] {
        let case = format!("{first}, then {tm:?}, then {next:?}");
        let dir = TempDir::new();
        let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
        let mut lines = vec![records()[1].clone()];
        lines[0]["snooze"] = json!(first);
        let issue = import(&mut store, &lines).unwrap().records[0].issue;
        if let Some((name, value)) = tm {
            let change = set_field(name, json!(value));
            unpassed(store.append(draft(issue, change)).unwrap());
        }
        lines[0]["title"] = json!("renamed at the source");
        let record = lines[0].as_object_mut().unwrap();
        record.remove("snooze");
        record.extend(next.map(|next| ("snooze".to_owned(), json!(next))));
        let outcome = import(&mut store, &lines).unwrap();
        let stored = field(&store, issue, "snooze");
        assert_eq!(stored, kept.map(|kept| json!(kept)), "{case}");
        assert_eq!(outcome.records[0].conflicts.len(), conflicts, "{case}");
    }
}

/// Another record's Link and a refused import's leftovers are the import's
/// own writes too.
#[test]
fn no_import_ends_a_snooze_a_record_still_gives() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = vec![records()[1].clone(), records()[1].clone()];
    lines[0]["snooze"] = json!("activity");
    lines[1]["source"] = json!("beads:b");
    let issue = import(&mut store, &lines).unwrap().records[0].issue;
    let held = |store: &Store| {
        let view = store.issue(issue).unwrap().unwrap();
        view.snoozed(store.utc_ms().unwrap()).is_some()
    };
    lines[1]["links"] = json!([{"type": "relates_to", "target": "beads:a"}]);
    import(&mut store, &lines).unwrap();
    assert!(held(&store), "a Link another record gives");

    lines[0]["title"] = json!("renamed at the source");
    lines[1]["parent"] = json!("beads:missing");
    import(&mut store, &lines).unwrap_err();
    assert!(!held(&store), "the refusal came after the rename");
    lines[1].as_object_mut().unwrap().remove("parent");
    import(&mut store, &lines).unwrap();
    assert!(held(&store), "the corrected file finishes it");
}

#[test]
fn a_snooze_the_source_adds_to_work_tm_started_is_a_conflict() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = vec![records()[1].clone()];
    let issue = import(&mut store, &lines).unwrap().records[0].issue;
    let start = draft(issue, set_field("status", json!("in_progress")));
    unpassed(store.append(start).unwrap());
    lines[0]["snooze"] = json!("2031-01-01T00:00:00Z");
    let before = ops(&store);
    let outcome = import(&mut store, &lines).unwrap();
    assert_eq!(ops(&store), before);
    let conflicts = &outcome.records[0].conflicts;
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].reason, Some("only todo work is snoozed"));
}

#[test]
fn a_snooze_written_with_an_offset_compares_as_the_time_it_is() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut line = records()[1].clone();
    line["snooze"] = json!("2031-01-01T00:00:00+02:00");
    let issue = import(&mut store, &[line.clone()]).unwrap().records[0].issue;
    let stored = field(&store, issue, "snooze");
    assert_eq!(stored, Some(json!("2030-12-31T22:00:00Z")));
    line["snooze"] = json!("2030-12-31T22:00:00Z");
    let again = import(&mut store, &[line]).unwrap();
    assert_eq!(again.records[0].conflicts, []);
    assert_eq!(again.records[0].batches, Vec::<Uuid>::new());
}

#[test]
fn a_record_without_a_snooze_leaves_tms_and_one_that_drops_its_own_clears_it() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = vec![records()[1].clone()];
    let parent = import(&mut store, &lines).unwrap().records[0].issue;
    let snooze = draft(parent, set_field("snooze", json!("activity")));
    let snoozed = unpassed(store.append(snooze).unwrap()).op_id;
    let again = import(&mut store, &lines).unwrap();
    assert_eq!(again.records[0].conflicts, []);
    assert_eq!(field(&store, parent, "snooze"), Some(json!("activity")));
    let held = |store: &Store| {
        let view = store.issue(parent).unwrap().unwrap();
        view.snoozed(store.utc_ms().unwrap()).is_some()
    };
    assert!(held(&store));
    lines[0]["comments"] = json!([{"id": "c1", "actor": "ana", "body": "news"}]);
    import(&mut store, &lines).unwrap();
    assert!(!held(&store), "a comment from the source is activity");
    unpassed(store.undo(&jace(), snoozed).unwrap().1);

    lines[0]["snooze"] = json!("2031-01-01T00:00:00Z");
    import(&mut store, &lines).unwrap();
    assert!(field(&store, parent, "snooze").is_some());
    lines[0].as_object_mut().unwrap().remove("snooze");
    import(&mut store, &lines).unwrap();
    assert_eq!(field(&store, parent, "snooze"), None);
}

#[test]
fn a_dropped_reference_clears_beside_a_type_that_does_not_carry_it() {
    let dir = TempDir::new();
    let mut scheme = support::scheme();
    let bug = scheme.types.iter_mut().find(|t| t.id == "bug").unwrap();
    bug.fields = Some(vec!["area".into()]);
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000)).with_scheme(scheme);
    let mut lines = records();
    lines[0]["fields"] = json!({"found_in": "beads:a"});
    let child = issue(&import(&mut store, &lines).unwrap(), "beads:a.1");
    lines[0]["type"] = json!("bug");
    lines[0]["fields"] = json!({});
    import(&mut store, &lines).unwrap();
    assert_eq!(field(&store, child, "type"), Some(json!("bug")));
    assert_eq!(field(&store, child, "found_in"), None);
}

#[test]
fn an_issue_reference_names_an_issue_as_a_string() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    for (value, reason) in [
        (json!(3), "names an Issue, written as its source, Key or id"),
        (json!("beads:nowhere"), "beads:nowhere names no Issue"),
    ] {
        let mut lines = records();
        lines[0]["fields"] = json!({ "found_in": value });
        let err = import(&mut store, &lines).unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
    }
}

#[test]
fn a_tm_record_refuses_a_reference_that_is_not_a_source() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let id = Uuid::now_v7();
    let stale = |issue: &str| {
        format!(
            "holds TM-1 as text, not as an Issue reference; clear it in the Workspace it \
             came from with tm edit {issue} --unset found_in and export again"
        )
    };
    for (source, key, refused) in [
        (format!("tm:{id}"), Some("OLD-7"), stale("OLD-7")),
        (format!("tm:{id}"), None, stale(&id.to_string())),
        // Read as a Key instead, which names no Issue in this store.
        (
            "beads:x".into(),
            Some("OLD-7"),
            "found_in TM-1 names no Issue".into(),
        ),
    ] {
        let mut lines = records();
        lines[0]["source"] = json!(source);
        lines[0]["key"] = json!(key);
        lines[0]["fields"] = json!({ "found_in": "TM-1" });
        let err = import(&mut store, &lines).unwrap_err().to_string();
        assert!(err.contains(&refused), "{source}: {err}");
    }
}

/// `err` refuses a record because `issue` changed while it was imported.
fn assert_changed(err: &StoreError, issue: Uuid) {
    let StoreError::RecordRefused { cause, .. } = err else {
        panic!("{err:?}");
    };
    assert!(
        matches!(&**cause, StoreError::ImportChanged(named) if named.id == issue),
        "{err:?}"
    );
}

#[test]
fn the_base_is_what_the_latest_import_wrote() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    import(&mut store, &records()).unwrap();
    let mut renamed = records();
    renamed[0]["title"] = json!("renamed");
    assert_eq!(
        import(&mut store, &renamed).unwrap().records[0].written,
        ["title"]
    );
    let before = ops(&store);
    let again = import(&mut store, &renamed).unwrap();
    assert!(
        again.records[0].written.is_empty(),
        "{:?}",
        again.records[0]
    );
    assert_eq!(ops(&store), before);
}

/// Imports `records`, edits the child in tm, changes the source, and
/// imports again; `between` runs before the second import.
fn reimport(between: impl FnOnce(Store, &TempDir) -> Store) -> (Store, RecordsImported, Uuid) {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_900_000_000_000);
    let mut store = store(&dir, &clock);
    let first = import(&mut store, &records()).unwrap();
    let child = issue(&first, "beads:a.1");
    unpassed(
        store
            .append_all(vec![
                draft(child, set_field("priority", json!("low"))),
                draft(child, set_field("status", json!("in_review"))),
            ])
            .unwrap(),
    );
    let mut changed = records();
    let source = changed[0].as_object_mut().unwrap();
    source.insert("title".into(), json!("child, renamed"));
    source.insert("status".into(), json!("done"));
    source.remove("assignee");
    source.insert("labels".into(), json!(["cli"]));
    source.remove("links");
    source.insert("updated_by".into(), json!("bo"));
    let mut store = between(store, &dir);
    let second = import(&mut store, &changed).unwrap();
    (store, second, child)
}

fn assert_three_way(store: &Store, second: &RecordsImported, child: Uuid) {
    let outcome = &second.records[0];
    assert_eq!(outcome.written, ["title", "assignee"]);
    assert_eq!(
        outcome.removed,
        [
            "labels/backend".to_owned(),
            format!("links/blocks/{}", issue(second, "beads:a"))
        ]
    );
    assert_eq!(outcome.conflicts.len(), 1, "{:?}", outcome.conflicts);
    assert_eq!(
        (
            outcome.conflicts[0].field.as_str(),
            &outcome.conflicts[0].tm,
            &outcome.conflicts[0].source
        ),
        ("status", &json!("in_review"), &json!("done"))
    );
    assert_eq!(field(store, child, "title"), Some(json!("child, renamed")));
    assert_eq!(
        field(store, child, "priority"),
        Some(json!("low")),
        "tm's edit stands"
    );
    assert_eq!(field(store, child, "status"), Some(json!("in_review")));
    assert_eq!(
        field(store, child, "assignee"),
        None,
        "dropped at the source"
    );
    assert_eq!(store.links(child).unwrap(), []);
    let writer: String = store
        .connection()
        .query_row(
            "SELECT actor FROM ops WHERE issue_id = ?1 AND field = 'title' ORDER BY seq DESC",
            [child.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(writer, "bo", "a re-import writes as updated_by");
}

#[test]
fn a_reimport_writes_what_only_the_source_changed_and_keeps_tm_edits() {
    let (store, second, child) = reimport(|store, _| store);
    assert_three_way(&store, &second, child);
}

#[test]
fn a_field_of_several_values_the_source_empties_keeps_only_what_tm_added() {
    for emptied in [json!({"paths": null}), json!({"paths": []}), json!({})] {
        let dir = TempDir::new();
        let mut scheme = support::scheme();
        let paths = Field::custom("paths", "Paths", FieldType::FilePaths, Vec::new());
        scheme.add_field(paths).unwrap();
        let mut store = store(&dir, &ManualClock::at(1_900_000_000_000)).with_scheme(scheme);
        let record = |fields: &Value| {
            json!({"_type": "issue", "source": "x:1", "project": "CPL", "type": "task",
                   "title": "t", "status": "todo", "fields": fields})
        };
        let given = record(&json!({"paths": ["src/a.rs", "src/b.rs"]}));
        let id = issue(&import(&mut store, &[given]).unwrap(), "x:1");
        let added = Change::Add {
            field: "paths".into(),
            label: "Paths".into(),
            elem: "src/tm.rs".into(),
            elem_label: None,
        };
        unpassed(store.append(draft(id, added)).unwrap());

        let again = import(&mut store, &[record(&emptied)]).unwrap();
        assert_eq!(again.records[0].conflicts, [], "{emptied}");
        let view = store.issue(id).unwrap().unwrap();
        let held: Vec<&String> = view.sets["paths"].keys().collect();
        assert_eq!(held, ["src/tm.rs"], "{emptied}");
    }
}

#[test]
fn what_an_import_wrote_survives_an_export_and_restore() {
    let (store, second, child) = reimport(|store, dir| {
        let mut out = Vec::new();
        store.export(&mut out, 1).unwrap();
        drop(store);
        let path = dir.path().join("restored.db");
        let mut copy = Store::open_with_clock(&path, Box::new(ManualClock::at(1_900_000_000_000)))
            .unwrap()
            .with_scheme(crate::support::scheme());
        copy.set_workspace_id(WORKSPACE).unwrap();
        copy.restore(&mut out.as_slice()).unwrap();
        copy
    });
    assert_three_way(&store, &second, child);
}

/// What tm changed since an export of this Workspace, a set and a cleared
/// value of each kind, survives importing that export's records.
#[test]
fn an_older_export_of_this_workspace_overwrites_nothing() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = store(&dir, &clock);
    let (issue, parent) = (new_issue(&mut store), new_issue(&mut store));
    let comment = |body: &str| Change::Comment { body: body.into() };
    unpassed(
        store
            .append_all(vec![
                draft(issue, set_field("assignee", json!("ana"))),
                draft(issue, set_field("parent", json!(parent.to_string()))),
                draft(issue, label("x", true)),
                draft(issue, comment("kept")),
            ])
            .unwrap(),
    );
    store.link(&jace(), "blocks", issue, parent).unwrap();
    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    clock.advance(1_000);
    unpassed(
        store
            .append_all(vec![
                draft(issue, set_field("title", json!("new"))),
                draft(issue, set_field("assignee", Value::Null)),
                draft(issue, set_field("parent", Value::Null)),
                draft(issue, label("x", false)),
                draft(issue, comment("later")),
            ])
            .unwrap(),
    );
    store.unlink(&jace(), "blocks", issue, parent).unwrap();
    let before = ops(&store);

    let imported = store.import_records(&mut out.as_slice(), &jace()).unwrap();
    assert_eq!(ops(&store), before, "nothing written");
    let outcome = &imported.records[0];
    assert!(!outcome.created);
    assert_eq!(outcome.issue, issue);
    assert_eq!(
        outcome
            .conflicts
            .iter()
            .map(|conflict| conflict.field.as_str())
            .collect::<Vec<_>>(),
        [
            "title".to_owned(),
            "assignee".to_owned(),
            "labels/x".to_owned(),
            "parent".to_owned(),
            format!("links/blocks/{parent}"),
        ]
    );
    assert_eq!(imported.records[1].conflicts, []);
    let view = store.issue(issue).unwrap().unwrap();
    assert_eq!(view.fields.get("title"), Some(&json!("new")));
    assert_eq!(view.fields.get("assignee"), None);
    assert_eq!(view.fields.get("parent"), None);
    assert_eq!(view.sets.get("labels"), None);
    assert_eq!(store.links(issue).unwrap(), []);
    let comments = store.comments(issue).unwrap();
    assert_eq!(comments.len(), 2, "no comment repeated: {comments:?}");
}

fn label(elem: &str, add: bool) -> Change {
    let (field, label, elem) = ("labels".into(), String::new(), elem.into());
    if add {
        Change::Add {
            field,
            label,
            elem,
            elem_label: None,
        }
    } else {
        Change::Remove {
            field,
            label,
            elem,
            elem_label: None,
        }
    }
}

#[test]
fn a_record_that_cannot_say_what_it_means_is_refused() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let refusal = |store: &mut Store, record: Value| match import(store, &[record]) {
        Err(StoreError::RecordRefused { cause, .. }) => cause.to_string(),
        other => panic!("{other:?}"),
    };
    let mut base = records()[1].clone();
    base["source"] = json!("beads:z");
    for (change, field) in [
        (json!({"fields": {"tags": "x"}}), "tags"),
        (json!({"fields": {"tags": [1]}}), "tags"),
        (json!({"fields": {"title": "shadow"}}), "title"),
        (json!({"fields": {"waiting_on": "kim"}}), "waiting_on"),
        (json!({"labels": ["Backend", "backend"]}), "labels"),
        (json!({"snooze": "activity", "status": "bogus"}), "status"),
        (json!({"snooze": "soon"}), "snooze"),
        (json!({"snooze": "activity", "status": "done"}), "snooze"),
        (json!({"snooze": "activity", "status": "triage"}), "snooze"),
        (
            json!({"links": [{"type": "a/b", "target": "beads:z"}]}),
            "links",
        ),
    ] {
        let mut record = base.clone();
        for (key, value) in change.as_object().unwrap() {
            record[key] = value.clone();
        }
        let before = ops(&store);
        let reason = refusal(&mut store, record);
        assert!(reason.starts_with(field), "{field}: {reason}");
        // Snoozes are written last, when a refusal would leave the rest.
        if field == "snooze" {
            assert_eq!(ops(&store), before, "{reason}");
        }
    }

    let mut repeated = base;
    repeated["comments"] = json!([
        {"id": "c1", "actor": "ana", "body": "one"},
        {"id": "c1", "actor": "ana", "body": "two"},
    ]);
    let err = import(&mut store, &[repeated]).unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidExport { reason, .. } if reason.contains("c1 appears twice")),
        "{err}"
    );
}

/// The merge rule is not transitive across acknowledged writes, so the base
/// is folded in replay order: (4,3,300), (5,4,100), (6,3,200) as server seq,
/// base seq and clock leave the third, while folding them in another order
/// leaves the second.
#[test]
fn the_base_is_folded_in_replay_order() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let source = format!("tm:{issue}");
    let acked = |store: &Store, change: Change, id, (server_seq, base_seq, ms), source| {
        let mut op = remote_op(7, issue, &change, Hlc::new(ms, 0), base_seq);
        op.op_id = Uuid::from_u128(id);
        op.source = source;
        insert_acked(store, &op, server_seq, 10_000_000);
    };
    acked(&store, Change::Create, 1, (1, 0, 10), None);
    acked(
        &store,
        set_field("type", json!("task")),
        2,
        (2, 1, 20),
        None,
    );
    acked(
        &store,
        set_field("status", json!("todo")),
        3,
        (3, 2, 30),
        None,
    );
    let writes = [
        (20, (4, 3, 300), "a"),
        (10, (5, 4, 100), "b"),
        (30, (6, 3, 200), "c"),
    ];
    for (id, version, title) in writes {
        let change = set_field("title", json!(title));
        acked(&store, change, id, version, Some(source.clone()));
    }
    store.rebuild().unwrap();
    assert_eq!(field(&store, issue, "title"), Some(json!("c")));
    let mut record = records()[1].clone();
    record["source"] = json!(source);
    record["title"] = json!("c");
    record["type"] = json!("task");
    let imported = import(&mut store, &[record]).unwrap();
    let outcome = &imported.records[0];
    assert_eq!(
        (outcome.written.len(), outcome.conflicts.len()),
        (0, 0),
        "the source still says c: {outcome:?}"
    );
}

#[test]
fn what_tm_added_since_an_older_export_is_a_conflict() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_000));
    let (issue, other) = (new_issue(&mut store), new_issue(&mut store));
    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    unpassed(store.append(draft(issue, label("new", true))).unwrap());
    store.link(&jace(), "blocks", issue, other).unwrap();
    let before = ops(&store);

    let imported = store.import_records(&mut out.as_slice(), &jace()).unwrap();
    assert_eq!(ops(&store), before, "nothing written");
    let fields: Vec<&str> = imported.records[0]
        .conflicts
        .iter()
        .map(|conflict| conflict.field.as_str())
        .collect();
    assert_eq!(
        fields,
        ["labels/new".to_owned(), format!("links/blocks/{other}")]
    );
}

#[test]
fn a_parent_reversed_between_two_records_moves() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let first = import(&mut store, &records()).unwrap();
    let (child, parent) = (issue(&first, "beads:a.1"), issue(&first, "beads:a"));
    let mut reversed = records();
    reversed[0].as_object_mut().unwrap().remove("parent");
    reversed[0].as_object_mut().unwrap().remove("links");
    reversed[1]["parent"] = json!("beads:a.1");
    reversed[1]["links"] = json!([{"type": "blocks", "target": "beads:a.1"}]);
    // The new parent's record first, so attaching before detaching would
    // close a cycle.
    reversed.reverse();
    import(&mut store, &reversed).unwrap();
    assert_eq!(field(&store, child, "parent"), None);
    assert_eq!(
        field(&store, parent, "parent"),
        Some(json!(child.to_string()))
    );
    assert_eq!(store.links(parent).unwrap()[0].other, child);
}

/// x, then y under x and z alone; then x under y and y under z, x's record
/// first: y must let go of x before x can go under y.
#[test]
fn a_parent_moved_to_another_issue_lets_go_first() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let record = |source: &str, parent: Option<&str>| {
        let mut record = json!({
            "_type": "issue", "source": source, "project": "CPL", "type": "task",
            "title": source, "status": "todo",
        });
        if let Some(parent) = parent {
            record["parent"] = json!(parent);
        }
        record
    };
    let first = import(
        &mut store,
        &[
            record("b:x", None),
            record("b:y", Some("b:x")),
            record("b:z", None),
        ],
    )
    .unwrap();
    import(
        &mut store,
        &[
            record("b:x", Some("b:y")),
            record("b:y", Some("b:z")),
            record("b:z", None),
        ],
    )
    .unwrap();
    let id = |source| issue(&first, source).to_string();
    assert_eq!(
        field(&store, issue(&first, "b:x"), "parent"),
        Some(json!(id("b:y")))
    );
    assert_eq!(
        field(&store, issue(&first, "b:y"), "parent"),
        Some(json!(id("b:z")))
    );
}

#[test]
fn a_comment_back_at_the_source_is_shown_again_unless_tm_hid_it() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let first = import(&mut store, &records()).unwrap();
    let child = issue(&first, "beads:a.1");
    let mut without = records();
    without[0]["comments"] = json!([]);
    import(&mut store, &without).unwrap();
    assert!(store.comments(child).unwrap()[0].retracted);

    let back = import(&mut store, &records()).unwrap();
    assert_eq!(back.records[0].written, ["comments/c1"]);
    let comment = store.comments(child).unwrap()[0].clone();
    assert!(!comment.retracted, "the import hid it");
    let gone_again = import(&mut store, &without).unwrap();
    assert_eq!(gone_again.records[0].removed, ["comments/c1"]);
    import(&mut store, &records()).unwrap();
    assert!(!store.comments(child).unwrap()[0].retracted);

    unpassed(
        store
            .append(tm_store::Draft {
                actor: tm_core::Actor::agent("claude", "ana"),
                ..draft(
                    child,
                    Change::Retract {
                        comment: comment.id,
                        retracted: true,
                    },
                )
            })
            .unwrap(),
    );
    let again = import(&mut store, &records()).unwrap();
    assert_eq!(again.records[0].written, Vec::<String>::new());
    assert_eq!(
        again.records[0].conflicts,
        [],
        "tm's change alone keeps, as a field's does"
    );
    assert!(store.comments(child).unwrap()[0].retracted, "tm hid it");
}

#[test]
fn a_mistake_in_any_record_is_refused_before_anything_is_written() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let before = ops(&store);
    let mut lines = records();
    lines[1]["links"] = json!([{"type": "dupe", "target": "beads:a.1"}]);
    let err = import(&mut store, &lines).unwrap_err();
    assert!(
        matches!(&err, StoreError::RecordRefused { line: 2, .. }),
        "{err}"
    );
    assert_eq!(ops(&store), before);
}

#[test]
fn a_number_reads_the_same_however_it_was_written() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut record = records()[1].clone();
    record["fields"] = json!({"area": 3.0});
    import(&mut store, &[record.clone()]).unwrap();
    record["fields"] = json!({"area": 4.0});
    let again = import(&mut store, &[record]).unwrap();
    assert_eq!(again.records[0].written, ["area"]);
    assert_eq!(again.records[0].conflicts, []);
}

#[test]
fn a_link_both_records_list_stays_while_either_lists_it() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = records();
    lines[0]["links"] = json!([{"type": "relates_to", "target": "beads:a"}]);
    lines[1]["links"] = json!([{"type": "relates_to", "target": "beads:a.1"}]);
    let first = import(&mut store, &lines).unwrap();
    let child = issue(&first, "beads:a.1");
    lines[0].as_object_mut().unwrap().remove("links");
    let second = import(&mut store, &lines).unwrap();
    assert!(
        second
            .records
            .iter()
            .all(|record| record.removed.is_empty())
    );
    assert_eq!(store.links(child).unwrap().len(), 1);
}

#[test]
fn a_comment_gone_from_the_source_is_retracted_once() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    import(&mut store, &records()).unwrap();
    let mut changed = records();
    changed[0]["comments"] = json!([
        {"id": "c2", "actor": "ana", "body": "second"},
    ]);
    let second = import(&mut store, &changed).unwrap();
    let child = second.records[0].issue;
    assert_eq!(second.records[0].written, ["comments/c2"]);
    assert_eq!(second.records[0].removed, ["comments/c1"]);
    let comments = store.comments(child).unwrap();
    assert_eq!(
        comments
            .iter()
            .map(|comment| (comment.body.as_str(), comment.retracted))
            .collect::<Vec<_>>(),
        [("first", true), ("second", false)]
    );

    // Shown again in tm, it stays shown.
    let first = comments[0].id;
    let retraction: Uuid = store
        .connection()
        .query_row(
            "SELECT b.batch FROM ops o JOIN op_batches b ON b.op_id = o.op_id
             WHERE o.kind = 'retract'",
            [],
            |row| {
                row.get::<_, Vec<u8>>(0)
                    .map(|id| Uuid::from_slice(&id).unwrap())
            },
        )
        .unwrap();
    store.undo(&jace(), retraction).unwrap_err();
    unpassed(
        store
            .append(tm_store::Draft {
                actor: tm_core::Actor::agent("claude", "ana"),
                ..draft(
                    child,
                    Change::Retract {
                        comment: first,
                        retracted: false,
                    },
                )
            })
            .unwrap(),
    );
    changed[0]["comments"][0]["body"] = json!("second, edited");
    let third = import(&mut store, &changed).unwrap();
    assert!(
        third.records[0].written.is_empty(),
        "{:?}",
        third.records[0]
    );
    assert_eq!(third.records[0].changed_comments, ["c2"]);
    assert!(!store.comments(child).unwrap()[0].retracted);
}

#[test]
fn a_project_line_makes_its_project() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = vec![json!({"_type": "project", "key": "tm", "name": "Task management"})];
    let mut record = records()[1].clone();
    record["project"] = json!("TM");
    lines.push(record);
    let imported = import(&mut store, &lines).unwrap();
    assert_eq!(imported.projects, ["TM"]);
    let view = store.issue(imported.records[0].issue).unwrap().unwrap();
    assert_eq!(view.key.as_deref(), Some("TM-1"));
    assert_eq!(
        import(&mut store, &lines).unwrap().projects,
        Vec::<String>::new()
    );
}

#[test]
fn a_refusal_after_a_new_project_names_its_batch() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let lines = [
        json!({"_type": "project", "key": "AA", "name": "A"}),
        json!({"_type": "project", "key": "1!", "name": "bad"}),
    ];
    let err = import(&mut store, &lines).unwrap_err();
    let StoreError::RecordRefused { line, written, .. } = &err else {
        panic!("{err}");
    };
    assert_eq!((*line, written.len()), (2, 1), "{err}");
    assert!(store.project_by_key("AA").unwrap().is_some());
}

#[test]
fn another_operation_format_is_read_for_its_records() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = vec![
        json!({"_type": "header", "format": "tm-export", "version": 1, "op_format": 99,
               "workspace": Uuid::now_v7(), "exported_ms": 1}),
        json!({"_type": "op", "shape": "whatever format 99 writes"}),
    ];
    lines.extend(records());
    let imported = import(&mut store, &lines).unwrap();
    assert_eq!(imported.records.len(), 2);
    assert_eq!(imported.records[0].line, 3);
}

#[test]
fn a_file_that_is_not_records_is_refused_before_anything_is_written() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let before = ops(&store);
    let mut twice = records();
    twice.push(records()[1].clone());
    let mut blank = records();
    blank[1]["source"] = json!(" ");
    let mut typo = records();
    typo[1]["asignee"] = json!("ana");
    for (lines, reason) in [
        (twice, "also line 2"),
        (blank, "blank"),
        (typo, "asignee"),
        (vec![json!({"_type": "memory"})], "not a record type"),
    ] {
        let err = import(&mut store, &lines).unwrap_err();
        assert!(
            matches!(&err, StoreError::InvalidExport { reason: r, .. } if r.contains(reason)),
            "{reason}: {err}"
        );
    }
    assert_eq!(ops(&store), before);
}

#[test]
fn a_refused_record_names_its_line_and_keeps_what_came_before() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = records();
    lines[0]["parent"] = json!("beads:missing");
    let err = import(&mut store, &lines).unwrap_err();
    let StoreError::RecordRefused {
        line,
        record,
        cause,
        written,
    } = &err
    else {
        panic!("{err}");
    };
    assert_eq!((*line, record.as_str()), (1, "beads:a.1"));
    assert_eq!(written.len(), 2, "both records' first batches stay: {err}");
    for batch in written {
        assert!(store.can_undo(*batch).unwrap(), "{batch}");
    }
    assert!(
        matches!(&**cause, StoreError::Invalid { field, .. } if field == "parent"),
        "{cause}"
    );
    assert_eq!(
        store
            .find("", tm_core::filter::Context::default())
            .unwrap()
            .len(),
        2
    );

    let mut untyped = records();
    untyped[1].as_object_mut().unwrap().remove("type");
    untyped[1]["source"] = json!("beads:b");
    untyped[1].as_object_mut().unwrap().remove("status");
    let err = import(&mut store, &untyped[1..]).unwrap_err();
    assert!(
        matches!(&err, StoreError::RecordRefused { cause, .. } if matches!(**cause, StoreError::MissingFields { .. })),
        "the ordinary write checks hold: {err}"
    );
}

#[test]
fn an_id_at_the_source_names_its_issue_or_comment_whatever_it_holds() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_000));
    let record = |source: &str, comment: &str| {
        json!({
            "_type": "issue", "source": source, "project": "CPL", "type": "task",
            "title": "t", "status": "todo", "reporter": "ana",
            "comments": [{"id": comment, "actor": "ana", "body": "x"}],
        })
    };
    let imported = import(
        &mut store,
        &[
            record("gh:o/r#12", "part#tail"),
            record("beads:x-1", "c1"),
            record("other:X-1", "c2"),
        ],
    )
    .unwrap();
    let hashed = issue(&imported, "gh:o/r#12");

    assert_eq!(store.issues_by_import_id("O/R#12").unwrap(), [hashed]);
    let comments = store.comments_by_import_id("PART#tail").unwrap();
    assert_eq!(comments.len(), 1, "{comments:?}");
    assert_eq!(comments[0].0, hashed);
    let shown = store.comments(hashed).unwrap();
    assert_eq!(shown[0].import_id.as_deref(), Some("part#tail"));
    assert_eq!(
        store.comments_by_import_id("tail").unwrap(),
        Vec::<(Uuid, Uuid)>::new()
    );
    assert_eq!(
        store.issues_by_import_id("x-1").unwrap().len(),
        2,
        "two sources"
    );
    assert_eq!(store.issues_by_import_id("X-1").unwrap().len(), 2);
    let bead = [issue(&imported, "beads:x-1")];
    assert_eq!(store.issues_by_import_id("Beads:X-1").unwrap(), bead);
    assert_eq!(
        store.issues_by_import_id("gone:x-1").unwrap(),
        Vec::<Uuid>::new()
    );
}

/// Each Check's text and whether it is done, in order.
fn checks(store: &Store, issue: Uuid) -> Vec<(String, bool)> {
    store
        .checks(issue)
        .unwrap()
        .into_iter()
        .map(|check| (check.text, check.done))
        .collect()
}

fn with_checks(checks: Value) -> Vec<Value> {
    let mut lines = records();
    lines[0]["checks"] = checks;
    lines
}

#[test]
fn checks_are_added_in_order_and_ticked_once_they_exist() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let lines = with_checks(json!([
        {"id": "k1", "text": "write it", "done": true},
        {"id": "k2", "text": "test it"},
        {"id": "k3", "text": "ship it", "done": true},
    ]));
    let first = import(&mut store, &lines).unwrap();
    let child = first.records[0].issue;
    assert_eq!(
        checks(&store, child),
        [
            ("write it".to_owned(), true),
            ("test it".to_owned(), false),
            ("ship it".to_owned(), true),
        ]
    );
    let written = &first.records[0].written;
    for name in [
        "checks/k1",
        "checks/k2",
        "checks/k3",
        "checks/k1/done",
        "checks/k3/done",
    ] {
        assert!(written.iter().any(|w| w == name), "{name} in {written:?}");
    }
    // The ticks' batch is named, so an undo reaches it.
    let tick_batch: Uuid = store
        .connection()
        .query_row(
            "SELECT b.batch FROM ops o JOIN op_batches b ON b.op_id = o.op_id
             WHERE o.kind = 'tick_check' LIMIT 1",
            [],
            |row| {
                row.get::<_, Vec<u8>>(0)
                    .map(|id| Uuid::from_slice(&id).unwrap())
            },
        )
        .unwrap();
    assert!(
        first.records[0].batches.contains(&tick_batch),
        "{:?}",
        first.records[0]
    );
    let before = ops(&store);
    let again = import(&mut store, &lines).unwrap();
    assert_eq!(
        ops(&store),
        before,
        "nothing written: {:?}",
        again.records[0]
    );
}

#[test]
fn a_reimport_compares_a_checks_text_and_done_three_ways() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let lines = with_checks(json!([
        {"id": "k1", "text": "write it"},
        {"id": "k2", "text": "test it"},
    ]));
    let child = import(&mut store, &lines).unwrap().records[0].issue;
    let ids: Vec<Uuid> = store
        .checks(child)
        .unwrap()
        .iter()
        .map(|check| check.id)
        .collect();
    // tm ticks k1 and rewords k2; the source rewords k1 and k2 and ticks k2.
    unpassed(
        store
            .append_all(vec![
                draft(
                    child,
                    Change::TickCheck {
                        check: ids[0],
                        done: true,
                    },
                ),
                draft(
                    child,
                    Change::EditCheck {
                        check: ids[1],
                        text: "test it in tm".into(),
                    },
                ),
            ])
            .unwrap(),
    );
    let changed = with_checks(json!([
        {"id": "k1", "text": "write it well"},
        {"id": "k2", "text": "test it at the source", "done": true},
    ]));
    let second = import(&mut store, &changed).unwrap();
    let outcome = &second.records[0];
    assert_eq!(outcome.written, ["checks/k1/text", "checks/k2/done"]);
    let conflicts: Vec<&str> = outcome.conflicts.iter().map(|c| c.field.as_str()).collect();
    assert_eq!(conflicts, ["checks/k2/text"]);
    assert_eq!(
        checks(&store, child),
        [
            ("write it well".to_owned(), true),
            ("test it in tm".to_owned(), true)
        ]
    );
}

#[test]
fn a_check_gone_from_the_source_is_removed_and_restored_when_back() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let both = with_checks(json!([
        {"id": "k1", "text": "write it"},
        {"id": "k2", "text": "test it"},
    ]));
    let child = import(&mut store, &both).unwrap().records[0].issue;
    let one = with_checks(json!([{"id": "k1", "text": "write it"}]));
    let dropped = import(&mut store, &one).unwrap();
    assert_eq!(dropped.records[0].removed, ["checks/k2"]);
    assert_eq!(checks(&store, child), [("write it".to_owned(), false)]);
    let back = import(&mut store, &both).unwrap();
    assert_eq!(back.records[0].written, ["checks/k2"]);
    assert_eq!(checks(&store, child).len(), 2);

    // Removed in tm, it stays removed when the source still lists it.
    let k2 = store.checks(child).unwrap()[1].id;
    unpassed(
        store
            .append(draft(
                child,
                Change::RemoveCheck {
                    check: k2,
                    removed: true,
                },
            ))
            .unwrap(),
    );
    let before = ops(&store);
    import(&mut store, &both).unwrap();
    assert_eq!(ops(&store), before);
    assert_eq!(checks(&store, child).len(), 1);

    // Restored in tm, it stays when the source still drops it.
    unpassed(
        store
            .append(draft(
                child,
                Change::RemoveCheck {
                    check: k2,
                    removed: false,
                },
            ))
            .unwrap(),
    );
    let before = ops(&store);
    import(&mut store, &one).unwrap();
    assert_eq!(ops(&store), before);
    assert_eq!(checks(&store, child).len(), 2);
}

#[test]
fn checks_round_trip_through_an_export() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let child = import(
        &mut store,
        &with_checks(json!([
            {"id": "k1", "text": "write it", "done": true},
            {"id": "k2", "text": "test it"},
            {"id": "k3", "text": "dropped"},
        ])),
    )
    .unwrap()
    .records[0]
        .issue;
    let k3 = store.checks(child).unwrap()[2].id;
    unpassed(
        store
            .append(draft(
                child,
                Change::RemoveCheck {
                    check: k3,
                    removed: true,
                },
            ))
            .unwrap(),
    );
    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    let before = ops(&store);
    store.import_records(&mut out.as_slice(), &jace()).unwrap();
    assert_eq!(
        ops(&store),
        before,
        "an export of this Workspace writes nothing"
    );
    // tm ticks a Check after the export; the older export does not untick it.
    let k2 = store.checks(child).unwrap()[1].id;
    unpassed(
        store
            .append(draft(
                child,
                Change::TickCheck {
                    check: k2,
                    done: true,
                },
            ))
            .unwrap(),
    );
    let older = store.import_records(&mut out.as_slice(), &jace()).unwrap();
    let outcome = older.records.iter().find(|r| r.issue == child).unwrap();
    let conflicts: Vec<String> = outcome.conflicts.iter().map(|c| c.field.clone()).collect();
    assert_eq!(conflicts, [format!("checks/{k2}/done")]);
    assert!(store.checks(child).unwrap()[1].done);
    unpassed(
        store
            .append(draft(
                child,
                Change::TickCheck {
                    check: k2,
                    done: false,
                },
            ))
            .unwrap(),
    );

    let elsewhere = TempDir::new();
    let mut fresh = Store::open_with_clock(
        &elsewhere.db(),
        Box::new(ManualClock::at(2_000_000_000_000)),
    )
    .unwrap()
    .with_scheme(crate::support::scheme());
    fresh.create_project(&jace(), "CPL", "Copilot").unwrap();
    let imported = fresh.import_records(&mut out.as_slice(), &jace()).unwrap();
    let copied = issue(&imported, &format!("tm:{child}"));
    assert_eq!(
        checks(&fresh, copied),
        [("write it".to_owned(), true), ("test it".to_owned(), false)],
        "the removed Check is not carried"
    );
}

#[test]
fn an_untick_in_tm_outlasts_a_source_that_still_has_it_done() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let lines = with_checks(json!([{"id": "k1", "text": "write it", "done": true}]));
    let child = import(&mut store, &lines).unwrap().records[0].issue;
    let k1 = store.checks(child).unwrap()[0].id;
    unpassed(
        store
            .append(draft(
                child,
                Change::TickCheck {
                    check: k1,
                    done: false,
                },
            ))
            .unwrap(),
    );
    let before = ops(&store);
    let again = import(&mut store, &lines).unwrap();
    assert_eq!(ops(&store), before, "{:?}", again.records[0]);
    assert_eq!(checks(&store, child), [("write it".to_owned(), false)]);
}

#[test]
fn a_check_back_at_the_source_is_restored_as_it_now_reads() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let both = with_checks(json!([
        {"id": "k1", "text": "write it"},
        {"id": "k2", "text": "test it", "done": true},
    ]));
    let child = import(&mut store, &both).unwrap().records[0].issue;
    import(
        &mut store,
        &with_checks(json!([{"id": "k1", "text": "write it"}])),
    )
    .unwrap();
    let back = with_checks(json!([
        {"id": "k1", "text": "write it"},
        {"id": "k2", "text": "test it again"},
    ]));
    import(&mut store, &back).unwrap();
    assert_eq!(
        checks(&store, child),
        [
            ("write it".to_owned(), false),
            ("test it again".to_owned(), false)
        ]
    );
    let before = ops(&store);
    import(&mut store, &back).unwrap();
    assert_eq!(ops(&store), before, "settled in one import");

    // Reworded in tm while removed, it is restored with tm's words, and the
    // source's other words are a conflict.
    let k2 = store.checks(child).unwrap()[1].id;
    import(
        &mut store,
        &with_checks(json!([{"id": "k1", "text": "write it"}])),
    )
    .unwrap();
    unpassed(
        store
            .append(draft(
                child,
                Change::EditCheck {
                    check: k2,
                    text: "tm words".into(),
                },
            ))
            .unwrap(),
    );
    let theirs = with_checks(json!([
        {"id": "k1", "text": "write it"},
        {"id": "k2", "text": "source words"},
    ]));
    let restored = import(&mut store, &theirs).unwrap();
    let conflicts: Vec<&str> = restored.records[0]
        .conflicts
        .iter()
        .map(|conflict| conflict.field.as_str())
        .collect();
    assert_eq!(conflicts, ["checks/k2/text"]);
    assert_eq!(checks(&store, child)[1], ("tm words".to_owned(), false));
}

#[test]
fn a_repeated_or_blank_check_is_refused_before_anything_is_written() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let before = ops(&store);
    for (lines, said) in [
        (
            with_checks(json!([{"id": "k1", "text": "a"}, {"id": "k1", "text": "b"}])),
            "Check id k1 appears twice",
        ),
        (
            with_checks(json!([{"id": "k1", "text": "  "}])),
            "Check k1's text is blank",
        ),
        (
            with_checks(json!([{"id": " ", "text": "a"}])),
            "a Check's id is blank",
        ),
    ] {
        let err = import(&mut store, &lines).unwrap_err();
        assert!(err.to_string().contains(said), "{err}");
    }
    assert_eq!(ops(&store), before);
}

#[test]
fn a_refused_parent_leaves_a_new_done_check_ticked() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = with_checks(json!([{"id": "k1", "text": "write it", "done": true}]));
    lines[0]["parent"] = json!("beads:missing");
    let err = import(&mut store, &lines).unwrap_err();
    assert!(err.to_string().contains("beads:missing"), "{err}");
    let child = store.issues_by_import_id("a.1").unwrap()[0];
    assert_eq!(checks(&store, child), [("write it".to_owned(), true)]);
}

#[test]
fn this_workspaces_export_names_only_checks_its_issue_holds() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let imported = import(
        &mut store,
        &with_checks(json!([{"id": "k1", "text": "write it"}])),
    )
    .unwrap();
    let (child, parent) = (issue(&imported, "beads:a.1"), issue(&imported, "beads:a"));
    let theirs = store.checks(child).unwrap()[0].id;
    unpassed(
        store
            .append(draft(
                parent,
                Change::AddCheck {
                    text: "on the parent".into(),
                },
            ))
            .unwrap(),
    );
    let foreign = store.checks(parent).unwrap()[0].id;
    let record = |source: String, checks: Value| {
        vec![json!({
            "_type": "issue", "source": source, "project": "CPL",
            "type": "task", "title": "child", "status": "in_progress", "checks": checks,
        })]
    };
    let own = |checks: Value| record(format!("tm:{child}"), checks);
    let before = ops(&store);
    for (lines, said) in [
        (
            own(json!([{"id": "not-a-uuid", "text": "x"}])),
            "Check not-a-uuid is not a Check id; this Workspace's export names its Checks by id, so add a new one with tm check".to_owned(),
        ),
        (
            record(
                format!("tm:{}", child.to_string().to_uppercase()),
                json!([{"id": "not-a-uuid", "text": "x"}]),
            ),
            "Check not-a-uuid is not a Check id".to_owned(),
        ),
        (
            own(json!([{"id": foreign.to_string(), "text": "x"}])),
            format!("Check {foreign} names no Check on this Issue"),
        ),
        (
            own(json!([
                {"id": theirs.to_string(), "text": "write it"},
                {"id": theirs.to_string().to_uppercase(), "text": "write it"},
            ])),
            "appears twice".to_owned(),
        ),
    ] {
        let err = import(&mut store, &lines).unwrap_err();
        assert!(err.to_string().contains(&said), "{err}");
    }
    assert_eq!(ops(&store), before, "nothing written");

    // A Check removed in tm since is still its Issue's, so the older export
    // re-imports, leaving it removed.
    unpassed(
        store
            .append(draft(
                child,
                Change::RemoveCheck {
                    check: theirs,
                    removed: true,
                },
            ))
            .unwrap(),
    );
    let before = ops(&store);
    import(
        &mut store,
        &own(json!([{"id": theirs.to_string(), "text": "write it"}])),
    )
    .unwrap();
    assert_eq!(ops(&store), before);
    assert_eq!(checks(&store, child), []);
}

#[test]
fn a_later_record_refused_leaves_an_earlier_done_check_ticked() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let mut lines = with_checks(json!([{"id": "k1", "text": "write it", "done": true}]));
    lines[0]["parent"] = Value::Null;
    lines[0]["links"] = json!([]);
    lines[1]["status"] = json!("nowhere");
    let err = import(&mut store, &lines).unwrap_err();
    assert!(err.to_string().contains("nowhere"), "{err}");
    let child = store.issues_by_import_id("a.1").unwrap()[0];
    assert_eq!(checks(&store, child), [("write it".to_owned(), true)]);
}

#[test]
fn a_checks_text_is_trimmed_and_whitespace_alone_is_no_change() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let padded = |text: &str| with_checks(json!([{"id": "k1", "text": text}]));
    let child = import(&mut store, &padded("  write it\n")).unwrap().records[0].issue;
    assert_eq!(checks(&store, child), [("write it".to_owned(), false)]);
    let before = ops(&store);
    let again = import(&mut store, &padded("write it  ")).unwrap();
    assert_eq!(ops(&store), before, "{:?}", again.records[0]);
    let reworded = import(&mut store, &padded(" write it well ")).unwrap();
    assert_eq!(reworded.records[0].written, ["checks/k1/text"]);
    assert_eq!(checks(&store, child), [("write it well".to_owned(), false)]);
}

#[test]
fn a_refused_tick_names_its_records_batch_as_written() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    store
        .connection()
        .execute_batch(
            "CREATE TRIGGER no_ticks BEFORE INSERT ON ops WHEN NEW.kind = 'tick_check'
             BEGIN SELECT RAISE(ABORT, 'no ticks'); END;",
        )
        .unwrap();
    let lines = with_checks(json!([{"id": "k1", "text": "write it", "done": true}]));
    let err = import(&mut store, &lines).unwrap_err();
    let StoreError::RecordRefused { line, written, .. } = err else {
        panic!("{err}");
    };
    assert_eq!(line, 1);
    let added: Uuid = store
        .connection()
        .query_row(
            "SELECT b.batch FROM ops o JOIN op_batches b ON b.op_id = o.op_id
             WHERE o.kind = 'add_check'",
            [],
            |row| {
                row.get::<_, Vec<u8>>(0)
                    .map(|id| Uuid::from_slice(&id).unwrap())
            },
        )
        .unwrap();
    assert_eq!(written, [added]);
}

#[test]
fn this_workspaces_export_finds_its_comments_however_its_source_is_spelled() {
    let dir = TempDir::new();
    let mut store = store(&dir, &ManualClock::at(1_900_000_000_000));
    let child = issue(&import(&mut store, &records()).unwrap(), "beads:a.1");
    let comment = store.comments(child).unwrap()[0].id;
    let before = ops(&store);
    let upper = vec![json!({
        "_type": "issue", "source": format!("tm:{}", child.to_string().to_uppercase()),
        "project": "CPL", "type": "task", "title": "child", "status": "in_progress",
        "comments": [{"id": comment.to_string(), "actor": "claude", "on_behalf_of": "ana",
                      "body": "first"}],
    })];
    import(&mut store, &upper).unwrap();
    assert_eq!(ops(&store), before, "the comment is not added again");
}
