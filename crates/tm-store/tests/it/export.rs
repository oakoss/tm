//! Export and restore: the log, verbatim, as JSONL (ADR 0013).

use std::path::Path;

use proptest::prelude::*;
use serde_json::{Value, json};
use tm_core::hlc::MAX_MS;
use tm_core::{Change, Hlc};
use tm_store::{Store, StoreError};
use uuid::Uuid;

use crate::rebuild::{Action, ISSUES, action, change, member, new_list, play_list};
use crate::support::{
    ManualClock, TempDir, claude, draft, dump, field, held, insert_acked, jace, new_issue, open,
    remote_op, set_field, unpassed,
};

const WORKSPACE: Uuid = Uuid::from_u128(0x0190_a000_0000_7000_8000_0000_0000_0001);

/// A Workspace's store with data.
fn source(dir: &TempDir, clock: &ManualClock) -> Store {
    let mut store = open(&dir.db(), clock);
    store.set_workspace_id(WORKSPACE).unwrap();
    store
}

/// A Workspace's store as restore finds it on a machine without it: no
/// operations at all.
fn empty(path: &Path, clock: &ManualClock, workspace: Uuid) -> Store {
    let mut store = Store::open_with_clock(path, Box::new(clock.clone())).unwrap();
    store.set_workspace_id(workspace).unwrap();
    store
}

fn export(store: &Store) -> Vec<u8> {
    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    out
}

fn lines(bytes: &[u8]) -> Vec<Value> {
    bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

fn to_bytes(records: &[Value]) -> Vec<u8> {
    records
        .iter()
        .flat_map(|record| {
            let mut line = serde_json::to_vec(record).unwrap();
            line.push(b'\n');
            line
        })
        .collect()
}

/// Applies `action` as the rebuild test does, but any refusal is fine: what
/// matters is the log it leaves.
fn play(store: &mut Store, (issues, list): (&[Uuid], Uuid), action: &Action, clock: &ManualClock) {
    match action {
        Action::Tick(ms) => clock.advance(i64::from(*ms)),
        Action::List(edit) => {
            let _ = play_list(store, list, edit);
        }
        Action::Member { issue, rank } => {
            let drafts = member(list, *rank)
                .into_iter()
                .map(|change| draft(issues[*issue], change));
            let _ = store.append_all(drafts.collect());
        }
        Action::Link {
            from,
            to,
            link_type,
            present,
        } => {
            let link_type = ["blocks", "relates_to"][*link_type];
            let _ = if *present {
                store.link(&jace(), link_type, issues[*from], issues[*to])
            } else {
                store.unlink(&jace(), link_type, issues[*from], issues[*to])
            };
        }
        Action::Claim { issue, release } => {
            let held = held(store, issues[*issue]);
            let _ = match (release, held) {
                (true, Some(claim)) => store.release(&jace(), issues[*issue], claim.id).map(|_| ()),
                _ => store.take(&claude(), issues[*issue], None).map(|_| ()),
            };
        }
        other => {
            if let Some((issue, change)) = change(other) {
                let _ = store.append(draft(issues[issue], change));
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// ADR 0013: a restored log is the same store, and exports the same bytes.
    #[test]
    fn a_restored_export_is_the_same_store_and_exports_the_same_bytes(
        actions in proptest::collection::vec(action(), 0..50),
    ) {
        let (dir, other) = (TempDir::new(), TempDir::new());
        let clock = ManualClock::at(1_000);
        let mut store = source(&dir, &clock);
        let issues: Vec<Uuid> = (0..ISSUES).map(|_| new_issue(&mut store)).collect();
        let list = new_list(&mut store);
        for action in &actions {
            play(&mut store, (&issues, list), action, &clock);
        }
        let first = export(&store);

        let mut copy = empty(&other.db(), &clock, WORKSPACE);
        let restored = copy.restore(&mut first.as_slice()).unwrap();
        prop_assert!(!restored.already_held);
        prop_assert_eq!(restored.unapplied, store.unapplied().unwrap().len());
        prop_assert_eq!(dump(&copy), dump(&store));
        prop_assert_eq!(export(&copy), first);
    }
}

#[test]
fn a_retracted_comment_keeps_its_words_through_a_restore() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let issue = new_issue(&mut store);
    let comment = unpassed(
        store
            .append(draft(
                issue,
                tm_core::Change::Comment {
                    body: "kept in the log".into(),
                },
            ))
            .unwrap(),
    )
    .op_id;
    unpassed(store.undo(&jace(), comment).unwrap().1);
    let mut copy = empty(&other.db(), &clock, WORKSPACE);
    copy.restore(&mut export(&store).as_slice()).unwrap();

    let retracted = copy.undo_candidates("jace", 10).unwrap();
    assert!(
        retracted.is_empty(),
        "undo state stays behind: {retracted:?}"
    );
    unpassed(
        copy.append(draft(
            issue,
            tm_core::Change::Retract {
                comment,
                retracted: false,
            },
        ))
        .unwrap(),
    );
    let shown = copy.comments(issue).unwrap();
    assert_eq!(
        (shown[0].body.as_str(), shown[0].retracted),
        ("kept in the log", false)
    );
}

#[test]
fn every_issue_is_exported_as_its_current_record() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let (child, parent) = (new_issue(&mut store), new_issue(&mut store));
    clock.advance(1_500);
    let add = |field: &str, elem: &str| tm_core::Change::Add {
        field: field.into(),
        label: String::new(),
        elem: elem.into(),
        elem_label: None,
    };
    let comment = |body: &str| tm_core::Change::Comment { body: body.into() };
    unpassed(
        store
            .append_all(vec![
                draft(child, set_field("priority", json!("high"))),
                draft(child, set_field("parent", json!(parent.to_string()))),
                draft(child, set_field("area", json!(3))),
                draft(child, add("labels", "Backend")),
                draft(child, add("tags", "x")),
                draft(child, comment("shown")),
            ])
            .unwrap(),
    );
    store.link(&jace(), "blocks", child, parent).unwrap();
    let hidden = unpassed(store.append(draft(child, comment("hidden"))).unwrap()).op_id;
    unpassed(store.undo(&jace(), hidden).unwrap().1);
    let shown = store.comments(child).unwrap()[0].id;

    let records: Vec<Value> = lines(&export(&store))
        .into_iter()
        .filter(|record| record["_type"] == "issue")
        .collect();
    assert_eq!(records.len(), 2);
    let tm = |id: Uuid| format!("tm:{id}");
    assert_eq!(
        records[0],
        json!({
            "_type": "issue",
            "source": tm(child),
            "project": "CPL",
            "key": "CPL-1",
            "type": "task",
            "title": "t",
            "status": "todo",
            "priority": "high",
            "reporter": "jace",
            "labels": ["Backend"],
            "parent": tm(parent),
            "links": [{"type": "blocks", "target": tm(parent)}],
            "comments": [{
                "id": shown.to_string(),
                "actor": "jace",
                "body": "shown",
                "at": "1970-01-01T00:00:02.5Z",
            }],
            "fields": {"area": 3, "tags": ["x"]},
            "created": "1970-01-01T00:00:01Z",
            "updated": "1970-01-01T00:00:02.5Z",
        })
    );
    assert_eq!(records[1]["source"], tm(parent), "ordered by id");
}

/// ADR 0016: a record names its list by source and name with its position,
/// never its rank; a project line names each live list with its Actors and
/// size, and a deleted list is not carried.
#[test]
fn a_record_carries_its_place_and_a_project_line_its_lists() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let [a, b, c] = [(); 3].map(|()| new_issue(&mut store));
    let actors = ["codex".to_owned(), "claude".to_owned()];
    let (docs, _) = store
        .create_shortlist(&jace(), crate::support::PROJECT, "docs", &actors, Some(5))
        .unwrap();
    store
        .shortlist_add(&jace(), docs, &[b, a], tm_store::Place::End)
        .unwrap();
    let (gone, _) = store
        .create_shortlist(&jace(), crate::support::PROJECT, "gone", &actors, None)
        .unwrap();
    store
        .shortlist_add(&jace(), gone, &[c], tm_store::Place::End)
        .unwrap();
    store.delete_shortlist(&jace(), gone).unwrap();

    let records = lines(&export(&store));
    let project = records
        .iter()
        .find(|record| record["_type"] == "project" && record["key"] == "CPL")
        .unwrap();
    let list = json!({
        "source": format!("tm:{docs}"),
        "name": "docs",
        "actors": ["claude", "codex"],
        "size": 5,
    });
    assert_eq!(project["shortlists"], json!([list]));
    let place = |issue: Uuid| {
        records
            .iter()
            .find(|record| record["source"] == format!("tm:{issue}"))
            .unwrap()["shortlist"]
            .clone()
    };
    let source = format!("tm:{docs}");
    let at = |position: u64| json!({"source": source, "name": "docs", "position": position});
    assert_eq!((place(b), place(a)), (at(1), at(2)));
    assert_eq!(place(c), Value::Null, "a deleted list is no list");
    for record in records.iter().filter(|record| record["_type"] == "issue") {
        let fields = &record["fields"];
        assert_eq!(fields.get("shortlist_rank"), None, "no rank in {record}");
        assert_eq!(fields.get("shortlist"), None, "{record}");
    }
}

#[test]
fn an_issue_record_carries_no_wait_on_a_question() {
    let dir = TempDir::new();
    let mut store = source(&dir, &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    store
        .ask(&jace(), issue, "Which?", &[], "kim", None)
        .unwrap();
    let records = lines(&export(&store));
    let record = records
        .iter()
        .find(|record| record["_type"] == "issue")
        .unwrap();
    assert_eq!(record["fields"].get("waiting_on"), None, "{record}");
}

#[test]
fn a_copy_of_a_store_in_use_holds_what_its_wal_holds() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let issue = new_issue(&mut store);
    store
        .connection()
        .execute_batch("PRAGMA wal_autocheckpoint = 0")
        .unwrap();
    unpassed(
        store
            .append(draft(issue, set_field("title", json!("in the wal"))))
            .unwrap(),
    );
    let beside = || {
        let mut names: Vec<_> = std::fs::read_dir(dir.db().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = beside();

    let copy = other.db();
    tm_store::copy_store(&dir.db(), &copy).unwrap();
    assert_eq!(beside(), before, "nothing made beside the store");
    let copied = Store::open_with_clock(&copy, Box::new(clock.clone())).unwrap();
    assert_eq!(field(&copied, issue, "title"), Some(json!("in the wal")));
}

#[test]
fn restoring_what_a_store_holds_writes_nothing() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    new_issue(&mut store);
    let file = export(&store);
    let mut copy = empty(&other.db(), &clock, WORKSPACE);
    copy.restore(&mut file.as_slice()).unwrap();

    let again = copy.restore(&mut file.as_slice()).unwrap();
    assert!(again.already_held);
    assert_eq!(again.newer, 0);
    assert_eq!(export(&copy), file);

    new_issue(&mut copy);
    let since = export(&copy);
    let more = op_count(&since) - op_count(&file);
    let again = copy.restore(&mut file.as_slice()).unwrap();
    assert!(again.already_held);
    assert_eq!(again.newer, more);
    assert_eq!(export(&copy), since);

    let err = store.restore(&mut since.as_slice()).unwrap_err();
    assert!(
        matches!(err, StoreError::WorkspaceNotEmpty { missing, .. } if missing == more),
        "{err}"
    );

    rusqlite::Connection::open(other.db())
        .unwrap()
        .execute_batch(
            "DROP TRIGGER ops_immutable;
             UPDATE ops SET op_hash = zeroblob(32) WHERE seq = 1;",
        )
        .unwrap();
    let err = copy.restore(&mut file.as_slice()).unwrap_err();
    assert!(
        matches!(err, StoreError::WorkspaceNotEmpty { missing: 1, .. }),
        "an operation held with another hash is not the file's: {err}"
    );
}

#[test]
fn a_file_cut_short_is_refused_and_one_without_a_count_says_so() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    new_issue(&mut store);
    let whole = lines(&export(&store));
    let mut copy = empty(&other.db(), &clock, WORKSPACE);
    // Into the store it came from, and one holding nothing.
    for kept in [1, whole.len() - 2] {
        let cut = to_bytes(&whole[..kept]);
        for store in [&mut store, &mut copy] {
            let err = store.restore(&mut cut.as_slice()).unwrap_err();
            assert!(
                matches!(&err, StoreError::InvalidExport { reason, .. } if reason.contains("cut short")),
                "{kept} lines: {err}"
            );
        }
    }

    // Without its last Issue the log is whole, but the records are not.
    let cut = &whole[..whole.len() - 1];
    let records = |lines: &[Value]| {
        let dir = TempDir::new();
        let mut store = source(&dir, &clock);
        store.import_records(&mut to_bytes(lines).as_slice(), &jace())
    };
    let err = records(cut).unwrap_err();
    assert!(err.to_string().contains("cut short"), "{err}");
    // A Workspace with no Issue yet, cut to its header.
    let bare = lines(&export(&source(&TempDir::new(), &clock)));
    assert!(records(&bare[..1]).is_err());
    let imported = records(&whole).unwrap();
    assert!(imported.counted && imported.records.len() == 1);
    assert_eq!(records(&cut[1..]).unwrap().records.len(), 0);

    let mut uncounted = whole.clone();
    for count in ["ops", "issues"] {
        uncounted[0].as_object_mut().unwrap().remove(count).unwrap();
    }
    assert!(!records(&uncounted).unwrap().counted);
    let restored = copy.restore(&mut to_bytes(&uncounted).as_slice()).unwrap();
    assert!(!restored.counted && !restored.already_held);
    let again = copy.restore(&mut to_bytes(&whole).as_slice()).unwrap();
    assert!(again.counted && again.already_held);
}

fn op_count(export: &[u8]) -> usize {
    let text = std::str::from_utf8(export).unwrap();
    text.lines()
        .filter(|line| line.starts_with(r#"{"_type":"op","#))
        .count()
}

#[test]
fn a_store_holding_other_operations_or_another_workspace_is_refused() {
    let (dir, other, third) = (TempDir::new(), TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    new_issue(&mut store);
    let file = export(&store);

    let mut busy = source(&other, &clock);
    let before = export(&busy);
    let err = busy.restore(&mut file.as_slice()).unwrap_err();
    assert!(matches!(err, StoreError::WorkspaceNotEmpty { .. }), "{err}");
    assert_eq!(export(&busy), before, "nothing written");

    let mut elsewhere = empty(&third.db(), &clock, Uuid::now_v7());
    let err = elsewhere.restore(&mut file.as_slice()).unwrap_err();
    assert!(
        matches!(err, StoreError::WorkspaceMismatch { given, .. } if given == WORKSPACE),
        "{err}"
    );
}

/// An operation line for `op`, its hash matching, with no field or element.
fn op_line(template: &Value, op: &tm_core::Op) -> Value {
    let mut line = template.clone();
    line["op_id"] = json!(op.op_id);
    line["issue_id"] = json!(op.subject);
    line["kind"] = json!(op.kind);
    line["replica_id"] = json!(op.replica_id);
    line["actor"] = json!(op.actor);
    line["hlc"] = json!(op.hlc.raw());
    line["base_seq"] = json!(op.base_seq);
    line["utc_ms"] = json!(op.utc_ms);
    line["offset_min"] = json!(op.offset_min);
    line["payload"] = json!(op.payload);
    line["field"] = Value::Null;
    line["elem"] = Value::Null;
    line["op_hash"] = json!(op.op_hash().iter().fold(String::new(), |mut hex, b| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
        hex
    }));
    line
}

#[test]
fn a_damaged_or_foreign_file_is_refused_by_line() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    new_issue(&mut store);
    let records = lines(&export(&store));
    let mut copy = empty(&other.db(), &clock, WORKSPACE);

    let last = records
        .iter()
        .rposition(|record| record["_type"] == "op")
        .unwrap();
    let status = records
        .iter()
        .position(|record| {
            record["_type"] == "op"
                && record["payload"]
                    .as_str()
                    .is_some_and(|p| p.contains(r#""field":"status""#) && p.contains("todo"))
        })
        .unwrap();
    let mut tampered = records.clone();
    tampered[status]["payload"] = json!(
        tampered[status]["payload"]
            .as_str()
            .unwrap()
            .replace("todo", "done")
    );
    let err = copy
        .restore(&mut to_bytes(&tampered).as_slice())
        .unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidExport { line, .. } if line == status + 1),
        "{err}"
    );

    let mut moved = records.clone();
    moved[last]["field"] = json!("description");
    let err = copy.restore(&mut to_bytes(&moved).as_slice()).unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidExport { reason, .. } if reason.contains("field")),
        "{err}"
    );

    let mut repeated = records.clone();
    repeated[last] = records[last - 1].clone();
    let err = copy
        .restore(&mut to_bytes(&repeated).as_slice())
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidExport { reason, .. } if reason.contains("twice")),
        "{err}"
    );

    let mut unreadable = records.clone();
    let mut op = remote_op(
        7,
        Uuid::now_v7(),
        &tm_core::Change::Create,
        Hlc::new(1_000, 0),
        0,
    );
    op.project = serde_json::from_value(records[last]["project"].clone()).unwrap();
    let line = |op: &tm_core::Op| op_line(&records[last], op);
    let mut early = records.clone();
    let mut before_epoch = op.clone();
    before_epoch.utc_ms = -1;
    early.insert(last + 1, line(&before_epoch));
    let err = copy.restore(&mut to_bytes(&early).as_slice()).unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidExport { line, reason } if *line == last + 2 && reason.contains("time")),
        "{err}"
    );

    op.payload = "not json".into();
    unreadable.insert(last + 1, line(&op));
    let err = copy
        .restore(&mut to_bytes(&unreadable).as_slice())
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidExport { line, reason } if *line == last + 2 && reason.contains("parse")),
        "{err}"
    );

    let mut newer = records.clone();
    newer[0]["op_format"] = json!(99);
    let err = copy.restore(&mut to_bytes(&newer).as_slice()).unwrap_err();
    assert!(
        matches!(err, StoreError::ExportFormat { found: 99, .. }),
        "{err}"
    );

    let err = copy
        .restore(&mut to_bytes(&records[1..]).as_slice())
        .unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidExport { line: 1, .. }),
        "{err}"
    );
    assert!(
        export(&copy).len() < export(&store).len(),
        "nothing written"
    );
}

/// No server caps the rank of what it never received, so only a clock past
/// it lets a later write win.
#[test]
fn writes_after_a_restore_win_whatever_clock_wrote_the_log() {
    for ahead_ms in [-900, 0, 60_000, 10_000_000] {
        let (dir, other) = (TempDir::new(), TempDir::new());
        let mut store = source(&dir, &ManualClock::at(1_000 + ahead_ms));
        let issue = new_issue(&mut store);
        let change = Change::Comment { body: "c".into() };
        let comment = unpassed(store.append(draft(issue, change)).unwrap()).op_id;

        let mut copy = empty(&other.db(), &ManualClock::at(1_000), WORKSPACE);
        copy.restore(&mut export(&store).as_slice()).unwrap();
        let mut write = |change| unpassed(copy.append(draft(issue, change)).unwrap()).op_id;
        write(set_field("title", json!("after")));
        write(Change::EditComment {
            comment,
            body: "corrected".into(),
        });
        let undone = write(set_field("priority", json!("high")));
        unpassed(copy.undo(&jace(), undone).unwrap().1);

        for rebuilt in [false, true] {
            if rebuilt {
                copy.rebuild().unwrap();
            }
            let case = format!("{ahead_ms} ms ahead, rebuilt: {rebuilt}");
            assert_eq!(field(&copy, issue, "title"), Some(json!("after")), "{case}");
            assert_eq!(copy.comments(issue).unwrap()[0].body, "corrected", "{case}");
            assert_eq!(
                field(&copy, issue, "priority"),
                Some(json!("none")),
                "{case}"
            );
        }
    }
}

#[test]
fn an_operation_at_the_clocks_limit_is_refused_and_one_before_it_can_be_edited() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let issue = new_issue(&mut store);
    let records = lines(&export(&store));
    let last = records
        .iter()
        .rposition(|record| record["_type"] == "op")
        .unwrap();
    let mut copy = empty(&other.db(), &clock, WORKSPACE);
    let mut restore = |ms| {
        let title = set_field("title", json!("late"));
        let mut op = remote_op(7, issue, &title, Hlc::new(ms, u16::MAX), 0);
        op.utc_ms = 1_000;
        let mut line = op_line(&records[last], &op);
        line["field"] = json!("title");
        let mut late = records.clone();
        late.insert(last + 1, line);
        late[0]["ops"] = json!(op_count(&to_bytes(&late)));
        copy.restore(&mut to_bytes(&late).as_slice())
    };
    let err = restore(MAX_MS).unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidExport { line, reason } if *line == last + 2 && reason.contains("limit")),
        "{err}"
    );
    restore(MAX_MS - 1).unwrap();
    unpassed(
        copy.append(draft(issue, set_field("title", json!("after"))))
            .unwrap(),
    );
    assert_eq!(field(&copy, issue, "title"), Some(json!("after")));
}

#[test]
fn a_restores_clock_passes_what_a_server_received_only_by_its_capped_rank() {
    let fast = Hlc::new(90_000_000, 0);
    for received_ms in [1_000, 10_000_000] {
        let (dir, other) = (TempDir::new(), TempDir::new());
        let store = source(&dir, &ManualClock::at(1_000));
        let issue = Uuid::now_v7();
        let create = remote_op(8, issue, &Change::Create, fast, 0);
        insert_acked(&store, &create, 1, received_ms);

        let mut copy = empty(&other.db(), &ManualClock::at(1_000), WORKSPACE);
        copy.restore(&mut export(&store).as_slice()).unwrap();
        let titled = draft(issue, set_field("title", json!("after")));
        let written = unpassed(copy.append(titled).unwrap());
        let rank = fast.capped(u64::try_from(received_ms).unwrap());
        assert!(written.hlc > rank, "{received_ms}: {:?}", written.hlc);
        assert!(written.hlc < fast, "{received_ms}: {:?}", written.hlc);
        assert_eq!(field(&copy, issue, "title"), Some(json!("after")));
    }
}
