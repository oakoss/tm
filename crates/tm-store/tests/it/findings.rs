//! Findings (ADR 0024) in the log and its projection.

use tm_core::finding::{Finding, Place, Set, State};
use tm_core::{Change, Hlc};
use tm_store::{Store, StoreError};
use uuid::Uuid;

use crate::support::{
    ManualClock, OTHER, PROJECT, TempDir, claude, insert_acked, jace, open, remote_op, unpassed,
};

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

const FIXED: State = State::Fixed { commit: None };

fn states(store: &Store) -> Vec<State> {
    let held = store.findings(PROJECT).unwrap();
    held.into_iter().map(|finding| finding.state).collect()
}

#[test]
fn undoing_a_settle_restores_the_state_before_and_undoing_an_add_removes_it() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let added = (store.add_finding(&claude(), PROJECT, finding("x"), State::Open)).unwrap();
    let first = store
        .settle_finding(&jace(), added.finding, accepted())
        .unwrap();
    let second = store.settle_finding(&jace(), added.finding, FIXED).unwrap();
    unpassed(store.undo(&jace(), second[0].op_id).unwrap().1);
    assert_eq!(states(&store), [accepted()]);
    unpassed(store.undo(&jace(), first[0].op_id).unwrap().1);
    assert_eq!(states(&store), [State::Open]);

    let removal = unpassed(store.undo(&claude(), added.ops[0].op_id).unwrap().1);
    assert_eq!(states(&store), []);
    let gone = store.settle_finding(&jace(), added.finding, FIXED);
    assert!(
        matches!(gone, Err(StoreError::UnknownFinding(_))),
        "{gone:?}"
    );
    unpassed(store.undo(&claude(), removal[0].op_id).unwrap().1);
    assert_eq!(states(&store), [State::Open]);
}

#[test]
fn a_finding_is_its_projects_and_one_added_settled_is_one_batch() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let added = (store.add_finding(&jace(), PROJECT, finding("x"), accepted())).unwrap();
    assert_eq!(states(&store), [accepted()]);
    assert_eq!(store.findings(OTHER).unwrap(), []);
    // The same words in another Project are another Finding.
    let other = (store.add_finding(&jace(), OTHER, finding("x"), State::Open)).unwrap();
    assert_ne!(other.finding, added.finding);
    unpassed(store.undo(&jace(), added.ops[0].op_id).unwrap().1);
    assert_eq!(states(&store), []);
    assert_eq!(store.findings(OTHER).unwrap().len(), 1);
}

#[test]
fn an_issue_a_finding_names_must_exist() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let nowhere = Uuid::from_u128(99);
    let on = Finding {
        issue: Some(nowhere),
        ..finding("x")
    };
    let refused = store.add_finding(&jace(), PROJECT, on, State::Open);
    assert!(
        matches!(refused, Err(StoreError::UnknownIssue(_))),
        "{refused:?}"
    );
    let added = (store.add_finding(&jace(), PROJECT, finding("x"), State::Open)).unwrap();
    let to = State::Deferred { issue: nowhere };
    let refused = store.settle_finding(&jace(), added.finding, to);
    assert!(
        matches!(refused, Err(StoreError::UnknownIssue(_))),
        "{refused:?}"
    );
}

#[test]
fn the_later_of_two_settles_wins_whichever_arrives_first() {
    let id = Uuid::now_v7();
    let set = |state| Change::SetFinding {
        set: Set::State(state),
    };
    let add = Change::AddFinding {
        finding: Box::new(finding("x")),
    };
    let ops = [
        remote_op(7, id, &add, Hlc::new(2, 0), 0),
        remote_op(7, id, &set(accepted()), Hlc::new(9, 0), 0),
        remote_op(8, id, &set(FIXED), Hlc::new(5, 0), 0),
    ];
    for order in [[0, 1, 2], [0, 2, 1]] {
        let dir = TempDir::new();
        let mut store = open(&dir.db(), &ManualClock::at(1_000));
        for (seq, n) in (100..).zip(order) {
            insert_acked(&store, &ops[n], seq, 1);
        }
        store.rebuild().unwrap();
        assert_eq!(states(&store), [accepted()], "{order:?}");
    }
}

#[test]
fn findings_survive_a_rebuild_and_a_restore() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let workspace = Uuid::from_u128(0x0190_a000_0000_7000_8000_0000_0000_0003);
    store.set_workspace_id(workspace).unwrap();
    let added = (store.add_finding(&claude(), PROJECT, finding("x"), State::Open)).unwrap();
    store.settle_finding(&jace(), added.finding, FIXED).unwrap();
    let before = store.findings(PROJECT).unwrap();
    assert_eq!(before[0].added_by, "claude");
    assert_eq!(before[0].settled_by.as_deref(), Some("jace"));
    store.rebuild().unwrap();
    assert_eq!(store.findings(PROJECT).unwrap(), before);
    let mut out = Vec::new();
    store.export(&mut out, 1).unwrap();
    let mut copy = Store::open_with_clock(&other.db(), Box::new(clock)).unwrap();
    copy.set_workspace_id(workspace).unwrap();
    copy.restore(&mut out.as_slice()).unwrap();
    assert_eq!(copy.findings(PROJECT).unwrap(), before);
}

#[test]
fn an_operation_that_cannot_apply_is_set_aside_and_changes_nothing() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let id = Uuid::now_v7();
    let set = |state| Change::SetFinding {
        set: Set::State(state),
    };
    let add = |text| Change::AddFinding {
        finding: Box::new(finding(text)),
    };
    let elsewhere = tm_core::Op {
        project: OTHER,
        ..remote_op(7, id, &set(FIXED), Hlc::new(9, 0), 0)
    };
    let ops = [
        remote_op(7, id, &add("x"), Hlc::new(2, 0), 0),
        remote_op(7, id, &add("another"), Hlc::new(3, 0), 0),
        remote_op(7, Uuid::now_v7(), &set(FIXED), Hlc::new(4, 0), 0),
        elsewhere,
    ];
    for (seq, op) in (100..).zip(&ops) {
        insert_acked(&store, op, seq, 1);
    }
    store.rebuild().unwrap();
    assert_eq!(store.unapplied().unwrap().len(), 3);
    let held = store.findings(PROJECT).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(
        (held[0].finding.text.as_str(), &held[0].state),
        ("x", &State::Open)
    );
}

#[test]
fn a_settle_waits_for_a_removed_finding_and_an_add_is_undone_once() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let added = (store.add_finding(&claude(), PROJECT, finding("x"), State::Open)).unwrap();
    let settled = store.settle_finding(&jace(), added.finding, FIXED).unwrap();
    unpassed(store.undo(&claude(), added.ops[0].op_id).unwrap().1);
    let waits = store
        .undo(&jace(), settled[0].op_id)
        .unwrap_err()
        .to_string();
    assert!(
        waits.contains("has been removed since; undo that first"),
        "{waits}"
    );
    let twice = store.undo(&claude(), added.ops[0].op_id).unwrap_err();
    assert!(matches!(twice, StoreError::CannotUndo { .. }), "{twice}");
}

#[test]
fn a_reopened_finding_names_nobody_as_settling_it() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let added = (store.add_finding(&claude(), PROJECT, finding("x"), State::Open)).unwrap();
    store.settle_finding(&jace(), added.finding, FIXED).unwrap();
    store
        .settle_finding(&jace(), added.finding, State::Open)
        .unwrap();
    let held = &store.findings(PROJECT).unwrap()[0];
    assert_eq!((&held.settled_by, held.settled_ms), (&None, None));
}
