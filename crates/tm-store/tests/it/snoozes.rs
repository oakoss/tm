//! Snoozes: an Issue out of the ready queue until a time or its next
//! activity, judged as it is read.

use serde_json::{Value, json};
use tm_core::actor::SessionId;
use tm_core::filter::Context;
use tm_core::gate::Gate;
use tm_core::snooze::{FIELD, Snooze};
use tm_core::{Change, Hlc};
use tm_store::{Draft, Store, StoreError};
use uuid::Uuid;

use crate::support::{
    ManualClock, TempDir, claude, draft, field, insert_acked, jace, new_issue, open, remote_op,
    set_field, unpassed,
};

const AT_5_000: &str = "1970-01-01T00:00:05Z";

fn write(store: &mut Store, issue: Uuid, name: &str, value: Value) -> Uuid {
    unpassed(store.append(draft(issue, set_field(name, value))).unwrap()).op_id
}

fn ready(store: &Store) -> Vec<Uuid> {
    (store.ready().unwrap().into_iter())
        .map(|ready| ready.issue)
        .collect()
}

/// The snooze `issue` holds now, which `is:snoozed` must agree on.
fn snoozed(store: &Store, issue: Uuid) -> Option<Snooze> {
    let view = store.issue(issue).unwrap().unwrap();
    let held = view.snoozed(store.utc_ms().unwrap());
    let found = |filter: &str| {
        let filter = format!("{filter} archived:true,false");
        let ids = store.find(&filter, Context { me: None }).unwrap();
        ids.contains(&issue)
    };
    assert_eq!(found("is:snoozed"), held.is_some());
    assert_eq!(found("-is:snoozed"), held.is_none());
    held
}

#[test]
fn only_what_a_snooze_alone_keeps_out_counts_as_snoozed_from_the_queue() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let [free, later, sooner, activity, gated, triage] = [(); 6].map(|()| new_issue(&mut store));
    write(&mut store, later, FIELD, json!("1970-01-01T00:00:09Z"));
    write(&mut store, sooner, FIELD, json!(AT_5_000));
    write(&mut store, activity, FIELD, json!("activity"));
    let gate = Gate::Timer { until_ms: 8_000 };
    unpassed(
        store
            .append(draft(gated, Change::AddGate { gate }))
            .unwrap(),
    );
    write(&mut store, gated, FIELD, json!("1970-01-01T00:00:03Z"));
    write(&mut store, triage, "status", json!("triage"));
    write(&mut store, triage, FIELD, json!("1970-01-01T00:00:02Z"));
    assert_eq!(ready(&store), [free]);
    let counted = store.snoozed_in(None).unwrap();
    assert_eq!((counted.total, counted.next), (3, Some((sooner, 5_000))));

    clock.set(5_000);
    let counted = store.snoozed_in(None).unwrap();
    assert_eq!((counted.total, counted.next), (2, Some((later, 9_000))));
    assert!(!ready(&store).contains(&gated), "its Gate still holds");
    clock.set(8_000);
    assert!(ready(&store).contains(&gated));
}

#[test]
fn a_snooze_until_a_time_ends_by_the_clock_with_nothing_written() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let issue = new_issue(&mut store);
    write(&mut store, issue, FIELD, json!(AT_5_000));
    write(&mut store, issue, "title", json!("an edit does not end it"));
    clock.set(4_999);
    assert_eq!(ready(&store), Vec::<Uuid>::new());
    assert_eq!(snoozed(&store, issue), Some(Snooze::Until(5_000)));
    clock.set(5_000);
    assert_eq!(ready(&store), [issue]);
    assert_eq!(snoozed(&store, issue), None);
    assert_eq!(field(&store, issue, FIELD), Some(json!(AT_5_000)));
}

#[test]
fn a_snooze_until_activity_ends_at_any_later_change() {
    let comment = Change::Comment {
        body: "back to this".into(),
    };
    for change in [comment, set_field("title", json!("renamed"))] {
        let dir = TempDir::new();
        let clock = ManualClock::at(1_000);
        let mut store = open(&dir.db(), &clock);
        let issue = new_issue(&mut store);
        write(&mut store, issue, FIELD, json!("activity"));
        clock.set(9_000);
        assert_eq!(ready(&store), Vec::<Uuid>::new());
        unpassed(store.append(draft(issue, change)).unwrap());
        assert_eq!(ready(&store), [issue]);
        assert_eq!(snoozed(&store, issue), None);

        clock.set(10_000);
        write(&mut store, issue, FIELD, json!("activity"));
        assert_eq!(ready(&store), Vec::<Uuid>::new(), "set again, it holds");
    }
}

#[test]
fn renewing_a_claim_is_no_activity() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let issue = new_issue(&mut store);
    let session = claude().in_session(SessionId::parse("s-1").unwrap());
    store.take(&session, issue, Some(9_000_000)).unwrap();
    unpassed(
        store
            .append(Draft {
                actor: session.clone(),
                ..draft(issue, set_field(FIELD, json!("activity")))
            })
            .unwrap(),
    );
    let before = store.claim_state(issue).unwrap();
    clock.set(7_000_000);
    store.heartbeat(&session, None).unwrap();
    assert_ne!(store.claim_state(issue).unwrap(), before, "it renewed");
    assert_eq!(snoozed(&store, issue), Some(Snooze::Activity));
}

#[test]
fn leaving_todo_clears_a_snooze_and_undo_restores_it() {
    for status in ["in_progress", "done", "cancelled", "triage"] {
        let dir = TempDir::new();
        let mut store = open(&dir.db(), &ManualClock::at(1_000));
        let issue = new_issue(&mut store);
        let snooze = write(&mut store, issue, FIELD, json!(AT_5_000));
        let moved = write(&mut store, issue, "status", json!(status));
        assert_eq!(field(&store, issue, FIELD), None, "{status}");
        unpassed(store.undo(&jace(), moved).unwrap().1);
        assert_eq!(field(&store, issue, FIELD), Some(json!(AT_5_000)));
        assert_eq!(ready(&store), Vec::<Uuid>::new(), "{status}");
        unpassed(store.undo(&jace(), snooze).unwrap().1);
        assert_eq!(ready(&store), [issue], "{status}");
    }
}

#[test]
fn an_issue_in_triage_can_be_snoozed_and_keeps_it_when_accepted() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    write(&mut store, issue, "status", json!("triage"));
    write(&mut store, issue, FIELD, json!(AT_5_000));
    assert!(snoozed(&store, issue).is_some());
    write(&mut store, issue, "status", json!("todo"));
    assert!(snoozed(&store, issue).is_some());
    assert_eq!(ready(&store), Vec::<Uuid>::new());
}

#[test]
fn an_archived_issue_is_not_snoozed() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    write(&mut store, issue, FIELD, json!(AT_5_000));
    write(&mut store, issue, "archived", json!(true));
    assert_eq!(snoozed(&store, issue), None);
}

#[test]
fn a_value_that_is_no_snooze_is_refused() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    for value in [json!("soon"), json!("2027-01-05"), json!(5_000)] {
        let err = store
            .append(draft(issue, set_field(FIELD, value.clone())))
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Invalid { .. }),
            "{value}: {err:?}"
        );
    }
}

type Case = (&'static str, [(Change, u64); 2], Option<Snooze>);

/// Another Replica's snooze, comment and move, in every order they can be
/// acknowledged in, read alike.
#[test]
fn a_snooze_reads_the_same_whatever_order_its_operations_replay_in() {
    let comment = Change::Comment { body: "hi".into() };
    let snooze = |value: &str| set_field(FIELD, json!(value));
    let cases: [Case; 4] = [
        (
            "a later comment ends one until activity",
            [(snooze("activity"), 2_000), (comment.clone(), 3_000)],
            None,
        ),
        (
            "an earlier comment does not",
            [(snooze("activity"), 3_000), (comment, 2_000)],
            Some(Snooze::Activity),
        ),
        (
            "the later of two snoozes wins",
            [(snooze("activity"), 2_000), (snooze(AT_5_000), 3_000)],
            Some(Snooze::Until(5_000)),
        ),
        (
            "a start on another Replica ends it",
            [
                (snooze(AT_5_000), 3_000),
                (set_field("status", json!("in_progress")), 2_000),
            ],
            None,
        ),
    ];
    for (case, ops, expected) in cases {
        for order in [[0, 1], [1, 0]] {
            let dir = TempDir::new();
            let mut store = open(&dir.db(), &ManualClock::at(4_000));
            let issue = Uuid::now_v7();
            let setup = [
                (Change::Create, 1_000),
                (set_field("type", json!("task")), 1_001),
                (set_field("status", json!("todo")), 1_002),
            ];
            let all = setup.iter().chain(order.iter().map(|at| &ops[*at]));
            for (seq, (change, ms)) in (1..).zip(all) {
                let op = remote_op(8, issue, change, Hlc::new(*ms, 0), 1);
                insert_acked(&store, &op, seq, 9_000);
            }
            store.rebuild().unwrap();
            assert_eq!(store.unapplied().unwrap(), [], "{case}");
            assert_eq!(snoozed(&store, issue), expected, "{case} {order:?}");
        }
    }
}
