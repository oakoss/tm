//! Findings in a tm export's project lines, and their record import
//! (ADR 0024).

use serde_json::{Value, json};
use tm_core::finding::{Finding, Lines, Place, Severity, State};
use tm_store::{ExportedFindingOutcome, FindingView, Store, StoreError};
use uuid::Uuid;

use crate::support::{
    ManualClock, PROJECT, TempDir, claude, insert_acked, jace, key, new_issue, open, remote_op,
    unpassed,
};

const WORKSPACE: Uuid = Uuid::from_u128(0x0190_a000_0000_7000_8000_0000_0000_0003);
type Edit = fn(&mut Vec<Value>);

const FIXED: State = State::Fixed { commit: None };

fn finding(text: &str) -> Finding {
    Finding {
        text: text.into(),
        places: vec![Place {
            path: "src/a.rs".into(),
            lines: None,
            quoted: None,
        }],
        issue: None,
        commit: None,
        severity: None,
        class: None,
        suggestion: None,
        reviewers: Vec::new(),
    }
}

fn accepted() -> State {
    State::Accepted {
        reason: "on purpose".into(),
    }
}

fn source(dir: &TempDir, clock: &ManualClock) -> Store {
    let mut store = open(&dir.db(), clock);
    store.set_workspace_id(WORKSPACE).unwrap();
    store
}

fn add(store: &mut Store, text: &str, state: State) -> Uuid {
    (store.add_finding(&jace(), PROJECT, finding(text), state))
        .unwrap()
        .finding
}

fn exported(store: &Store) -> Vec<u8> {
    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    out
}

/// `out` with its project line's Findings changed by `edit`.
fn edited(out: &[u8], edit: impl Fn(&mut Vec<Value>)) -> Vec<u8> {
    let lines = out.split(|b| *b == b'\n').filter(|line| !line.is_empty());
    let mut again = Vec::new();
    for line in lines {
        let mut line: Value = serde_json::from_slice(line).unwrap();
        if let Some(findings) = line.get_mut("findings").and_then(Value::as_array_mut) {
            edit(findings);
        }
        again.extend(line.to_string().into_bytes());
        again.push(b'\n');
    }
    again
}

fn import(store: &mut Store, out: &[u8]) -> Vec<ExportedFindingOutcome> {
    let mut lines = out;
    store.import_records(&mut lines, &jace()).unwrap().findings
}

fn ops(store: &Store) -> i64 {
    (store.connection())
        .query_row("SELECT count(*) FROM ops", [], |row| row.get(0))
        .unwrap()
}

/// A Finding as two stores can share it: its Issues by Key, its id left out.
fn portable(store: &Store, view: FindingView) -> Value {
    let named = |issue: Option<Uuid>| issue.map(|issue| key(store, issue));
    let carrier = match view.state {
        State::Deferred { issue } => Some(issue),
        _ => None,
    };
    let state = carrier.map_or_else(|| json!(view.state), |_| json!("deferred"));
    json!({
        "issue": named(view.finding.issue),
        "content": Finding { issue: None, ..view.finding },
        "state": state,
        "carrier": named(carrier),
        "added": [json!(view.added_by), json!(view.added_for), json!(view.added_ms)],
        "settled": [json!(view.settled_by), json!(view.settled_for), json!(view.settled_ms)],
    })
}

fn all(store: &Store) -> Vec<Value> {
    let held = store.findings(PROJECT).unwrap();
    held.into_iter().map(|view| portable(store, view)).collect()
}

fn state(store: &Store, text: &str) -> State {
    let held = store.findings(PROJECT).unwrap();
    let found = held.into_iter().find(|view| view.finding.text == text);
    found.unwrap().state
}

#[test]
fn a_records_import_brings_each_finding_with_its_issues_people_and_times() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let (reviewed, carrier) = (new_issue(&mut store), new_issue(&mut store));
    let full = Finding {
        places: vec![Place {
            path: "src/b.rs".into(),
            lines: Some(Lines { first: 2, last: 3 }),
            quoted: Some("two\nthree".into()),
        }],
        issue: Some(reviewed),
        commit: Some("abc123".into()),
        severity: Some(Severity::High),
        class: Some("naming".into()),
        suggestion: Some("rename it".into()),
        reviewers: vec!["codex".into()],
        ..finding("full")
    };
    let full = (store.add_finding(&claude(), PROJECT, full, State::Open)).unwrap();
    clock.advance(5_000);
    let to = State::Deferred { issue: carrier };
    store.settle_finding(&claude(), full.finding, to).unwrap();
    add(&mut store, "open", State::Open);
    add(&mut store, "left", accepted());
    let gone = (store.add_finding(&jace(), PROJECT, finding("gone"), State::Open)).unwrap();
    unpassed(store.undo(&jace(), gone.ops[0].op_id).unwrap().1);
    let out = exported(&store);

    clock.advance(60_000);
    let mut fresh = open(&other.db(), &clock);
    // Its own Issue, so the incoming ones get other ids and Keys.
    new_issue(&mut fresh);
    let imported = import(&mut fresh, &out);
    assert_eq!(imported.len(), 3, "a removed one is not carried");
    assert!(imported.iter().all(|held| held.created));
    let renumbered = |mut held: Value| {
        for name in ["issue", "carrier"] {
            held[name] = match held[name].as_str() {
                Some("CPL-1") => json!("CPL-2"),
                Some("CPL-2") => json!("CPL-3"),
                _ => Value::Null,
            };
        }
        held
    };
    let expected: Vec<Value> = all(&store).into_iter().map(renumbered).collect();
    assert_eq!(expected[2]["issue"], "CPL-2");
    assert_eq!(expected[2]["carrier"], "CPL-3");
    assert_eq!(all(&fresh), expected, "in the same order too");

    let before = ops(&fresh);
    let again = import(&mut fresh, &out);
    assert!(
        again
            .iter()
            .all(|held| !held.created && held.conflicts.is_empty())
    );
    assert_eq!(ops(&fresh), before, "a second import writes nothing");

    let batch = imported[2].batches[0];
    unpassed(fresh.undo(&jace(), batch).unwrap().1);
    assert_eq!(all(&fresh).len(), 2, "one undo takes back one Finding");
}

#[test]
fn a_re_import_writes_a_state_only_the_source_changed() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let ids = ["source", "tm", "both"].map(|text| add(&mut store, text, State::Open));
    let mut here = open(&other.db(), &clock);
    import(&mut here, &exported(&store));

    let held = here.findings(PROJECT).unwrap();
    let local = |text: &str| {
        held.iter()
            .find(|view| view.finding.text == text)
            .unwrap()
            .id
    };
    for text in ["tm", "both"] {
        here.settle_finding(&jace(), local(text), accepted())
            .unwrap();
    }
    store.settle_finding(&jace(), ids[0], FIXED).unwrap();
    store.settle_finding(&jace(), ids[2], FIXED).unwrap();
    let outcomes = import(&mut here, &exported(&store));
    assert_eq!(state(&here, "source"), FIXED);
    assert_eq!(state(&here, "tm"), accepted());
    assert_eq!(state(&here, "both"), accepted());
    assert_eq!(outcomes[0].written, ["state"]);
    assert!(outcomes[1].written.is_empty() && outcomes[1].conflicts.is_empty());
    let conflict = &outcomes[2].conflicts[0];
    assert_eq!(conflict.tm, json!(accepted()));
    assert_eq!(conflict.source, json!(FIXED));

    // From the state the last import wrote, not the one it was added in.
    store.settle_finding(&jace(), ids[0], State::Open).unwrap();
    import(&mut here, &exported(&store));
    assert_eq!(state(&here, "source"), State::Open);
}

#[test]
fn an_older_export_of_this_workspace_overwrites_no_state() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let id = add(&mut store, "x", State::Open);
    let out = exported(&store);
    store.settle_finding(&jace(), id, FIXED).unwrap();
    let before = ops(&store);
    let outcomes = import(&mut store, &out);
    assert_eq!(outcomes[0].finding, id);
    assert_eq!(outcomes[0].conflicts.len(), 1);
    assert_eq!(state(&store, "x"), FIXED);
    assert_eq!(ops(&store), before);
}

#[test]
fn a_finding_removed_here_stays_removed() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    add(&mut store, "x", accepted());
    let out = exported(&store);
    let mut here = open(&other.db(), &clock);
    let batch = import(&mut here, &out)[0].batches[0];
    unpassed(here.undo(&jace(), batch).unwrap().1);
    let outcomes = import(&mut here, &out);
    assert!(outcomes[0].removed && outcomes[0].batches.is_empty());
    assert_eq!(all(&here).len(), 0);
}

#[test]
fn the_same_finding_held_here_is_met_not_doubled() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    add(&mut store, "reads  it twice", FIXED);
    let mut here = open(&other.db(), &clock);
    let id = add(&mut here, "reads it twice", accepted());
    let out = exported(&store);
    let outcomes = import(&mut here, &out);
    assert_eq!(outcomes[0].finding, id);
    assert!(outcomes[0].by_sameness);
    assert_eq!(outcomes[0].conflicts.len(), 1);
    assert_eq!(state(&here, "reads it twice"), accepted());
    assert_eq!(all(&here).len(), 1);

    // The match is no state the source gave it, so it still overwrites none.
    here.settle_finding(&jace(), id, State::Open).unwrap();
    let again = import(&mut here, &out);
    assert_eq!(again[0].conflicts.len(), 1);
    assert!(!again[0].by_sameness && again[0].batches.is_empty());
    assert_eq!(state(&here, "reads it twice"), State::Open);
}

#[test]
fn a_matched_finding_is_found_by_its_source_after() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    let first = (store.add_finding(&jace(), PROJECT, finding("x"), State::Open)).unwrap();
    let mut here = open(&other.db(), &clock);
    let local = (here.add_finding(&jace(), PROJECT, finding("x"), State::Open)).unwrap();
    import(&mut here, &exported(&store));

    // A twin in the source leaves the matched one no longer the only one.
    let undone = unpassed(store.undo(&jace(), first.ops[0].op_id).unwrap().1);
    add(&mut store, "x", State::Open);
    unpassed(store.undo(&jace(), undone[0].op_id).unwrap().1);
    let out = exported(&store);
    assert_eq!(import(&mut here, &out)[0].finding, local.finding);
    assert_eq!(all(&here).len(), 2, "only the twin is added");

    unpassed(here.undo(&jace(), local.ops[0].op_id).unwrap().1);
    assert!(import(&mut here, &out)[0].removed);
    assert_eq!(all(&here).len(), 1, "one removed here stays removed");
}

#[test]
fn a_finding_held_in_another_project_is_refused() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    add(&mut store, "x", State::Open);
    let out = String::from_utf8(exported(&store)).unwrap();
    let moved: Vec<String> = (out.lines())
        .map(|line| {
            if line.contains("\"findings\"") {
                line.replace("CPL", "OPS")
            } else {
                line.to_owned()
            }
        })
        .collect();
    let before = ops(&store);
    let refused = store.import_records(&mut moved.join("\n").as_bytes(), &jace());
    let Err(StoreError::RecordRefused { cause, .. }) = &refused else {
        panic!("{refused:?}");
    };
    assert!(cause.to_string().contains("another Project"), "{cause}");
    assert_eq!(ops(&store), before);
}

/// Two Replicas adding the same Finding leave two, which stay two.
#[test]
fn two_alike_in_one_export_both_import() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    for n in 1..=2 {
        let change = tm_core::Change::AddFinding {
            finding: Box::new(finding("x")),
        };
        let clock = tm_core::Hlc::new(500 + n, 0);
        let op = remote_op(7, Uuid::now_v7(), &change, clock, 0);
        insert_acked(&store, &op, i64::try_from(n).unwrap() + 100, 1);
    }
    store.rebuild().unwrap();
    let out = exported(&store);
    let mut here = open(&other.db(), &clock);
    add(&mut here, "x", State::Open);
    assert!(import(&mut here, &out).iter().all(|held| held.created));
    assert_eq!(all(&here).len(), 3);

    // Nor is one of several here picked for one incoming.
    let one = TempDir::new();
    let mut single = source(&one, &clock);
    add(&mut single, "x", State::Open);
    assert!(import(&mut here, &exported(&single))[0].created);
}

#[test]
fn a_finding_no_store_can_hold_is_refused_before_anything_is_written() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    new_issue(&mut store);
    add(&mut store, "x", accepted());
    let out = exported(&store);
    let mut here = open(&other.db(), &clock);
    let before = ops(&here);
    let cases: [(&str, Edit); 11] = [
        ("names no tm id", |held| held[0]["source"] = json!("x:1")),
        ("is named twice", |held| held.push(held[0].clone())),
        ("is named twice", |held| {
            let mut again = held[0].clone();
            let id = again["source"].as_str().unwrap()[3..].to_uppercase();
            again["source"] = json!(format!("tm:{id}"));
            held.push(again);
        }),
        ("added_by", |held| held[0]["added_by"] = json!(" ")),
        ("added_for", |held| held[0]["added_for"] = json!("a\u{7}")),
        ("settled_by", |held| held[0]["settled_by"] = json!("a\u{7}")),
        ("settled_for", |held| held[0]["settled_for"] = json!("")),
        ("path", |held| {
            held[0]["finding"]["places"][0]["path"] = json!("../a.rs");
        }),
        ("reason", |held| held[0]["state"]["reason"] = json!(" ")),
        ("added", |held| held[0]["added"] = json!("yesterday")),
        ("settled", |held| held[0]["settled"] = json!("yesterday")),
    ];
    for (why, edit) in cases {
        let out = edited(&out, edit);
        let refused = here.import_records(&mut out.as_slice(), &jace());
        let Err(StoreError::InvalidExport { reason, .. }) = &refused else {
            panic!("{why}: {refused:?}");
        };
        assert!(reason.contains(why), "{why}: {reason}");
        assert_eq!(ops(&here), before, "{why}");
    }
}

#[test]
fn a_finding_whose_issue_the_file_lacks_is_refused_naming_what_was_written() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = source(&dir, &clock);
    new_issue(&mut store);
    add(&mut store, "x", State::Open);
    let nowhere = Uuid::from_u128(99);
    let out = edited(&exported(&store), |held| {
        held[0]["finding"]["issue"] = json!(nowhere);
    });
    let mut here = open(&other.db(), &clock);
    let refused = here.import_records(&mut out.as_slice(), &jace());
    let Err(StoreError::RecordRefused { cause, written, .. }) = &refused else {
        panic!("{refused:?}");
    };
    assert!(cause.to_string().contains(&nowhere.to_string()), "{cause}");
    assert_eq!(written.len(), 1, "the Issue's batch stays, and is named");
}
