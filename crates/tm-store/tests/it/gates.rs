//! Gates: a timer holds its Issue back until its time, read against the
//! clock, or until it is lifted (ADR 0023).

use tm_core::filter::Context;
use tm_core::gate::Gate;
use tm_core::{Change, Hlc};
use tm_store::{Store, StoreError};
use uuid::Uuid;

use crate::support::{
    ManualClock, TempDir, draft, insert_acked, jace, new_issue, open, remote_op, unpassed,
};

/// `ops` on `issue` from other Replicas, acknowledged from server position
/// `from` in the order given, creating it first when `from` is 1, then
/// replayed.
fn replayed(store: Store, issue: Uuid, from: i64, ops: &[(Change, u64)]) -> Store {
    if from == 1 {
        let create = remote_op(7, issue, &Change::Create, Hlc::new(1_000, 0), 0);
        insert_acked(&store, &create, 1, 9_000);
    }
    for (seq, (change, ms)) in (from + 1..).zip(ops) {
        let op = remote_op(8, issue, change, Hlc::new(*ms, 0), 1);
        insert_acked(&store, &op, seq, 9_000);
    }
    let mut store = store;
    store.rebuild().unwrap();
    store
}

#[test]
fn a_lift_replayed_before_its_gate_still_lifts_it() {
    let dir = TempDir::new();
    let store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let add = remote_op(
        7,
        issue,
        &Change::AddGate {
            gate: Gate::Human { of: "kim".into() },
        },
        Hlc::new(2_000, 0),
        1,
    );
    let lift = Change::LiftGate {
        gate: add.op_id,
        lifted: true,
    };
    let store = replayed(store, issue, 1, &[(lift, 3_000)]);
    insert_acked(&store, &add, 3, 9_000);
    let mut store = store;
    store.rebuild().unwrap();
    assert_eq!(store.gates(issue).unwrap(), []);
    assert_eq!(waiting_on(&store, issue), None);
    assert!(!blocked(&store).contains(&issue));
    assert_eq!(store.unapplied().unwrap(), []);
}

#[test]
fn a_replayed_lift_of_another_issues_gate_is_not_applied() {
    let dir = TempDir::new();
    let store = open(&dir.db(), &ManualClock::at(1_000));
    let (issue, other) = (Uuid::now_v7(), Uuid::now_v7());
    let gate = Gate::Timer { until_ms: 9_000 };
    let store = replayed(store, other, 1, &[(Change::AddGate { gate }, 2_000)]);
    let gate = store.gates(other).unwrap()[0].id;
    let create = remote_op(7, issue, &Change::Create, Hlc::new(1_000, 0), 0);
    insert_acked(&store, &create, 3, 9_000);
    let lift = Change::LiftGate { gate, lifted: true };
    let store = replayed(store, issue, 3, &[(lift, 3_000)]);
    assert!(store.gates(other).unwrap()[0].holds);
    assert_eq!(store.unapplied().unwrap().len(), 1);
}

/// Two Replicas each asked, so two questions are open; answering one leaves
/// the Issue waiting on the other, whatever order the Gates replay in.
#[test]
fn waiting_on_follows_the_newest_question_still_open() {
    let dir = TempDir::new();
    let store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let human = |of: &str| Change::AddGate {
        gate: Gate::Human { of: of.into() },
    };
    let store = replayed(
        store,
        issue,
        1,
        &[(human("lee"), 3_000), (human("kim"), 2_000)],
    );
    assert_eq!(waiting_on(&store, issue).as_deref(), Some("lee"));
    let lee = (store.gates(issue).unwrap().into_iter())
        .find(|gate| gate.gate == Gate::Human { of: "lee".into() })
        .unwrap()
        .id;
    let lift = Change::LiftGate {
        gate: lee,
        lifted: true,
    };
    let store = replayed(store, issue, 3, &[(lift, 4_000)]);
    assert_eq!(waiting_on(&store, issue).as_deref(), Some("kim"));
    assert!(blocked(&store).contains(&issue));
}

type Case<'a> = (&'a str, Vec<(Change, u64)>, Option<&'a str>);

/// Each case's operations, replayed in every order they can be acknowledged
/// in, leave the one `waiting_on` the case names.
#[test]
fn waiting_on_is_the_same_whatever_order_its_sources_replay_in() {
    let field = |value: serde_json::Value| crate::support::set_field("waiting_on", value);
    let kim = remote_op(
        7,
        Uuid::nil(),
        &Change::AddGate {
            gate: Gate::Human { of: "kim".into() },
        },
        Hlc::new(3_000, 0),
        1,
    );
    let lift_kim = Change::LiftGate {
        gate: kim.op_id,
        lifted: true,
    };
    let add_kim = kim.change().unwrap();
    let cases: [Case<'_>; 4] = [
        (
            "an older bare wait yields to an open question",
            vec![(field("alice".into()), 2_000), (add_kim.clone(), 3_000)],
            Some("kim"),
        ),
        (
            "a newer bare clear leaves an open question waiting",
            vec![
                (add_kim.clone(), 3_000),
                (field(serde_json::Value::Null), 4_000),
            ],
            Some("kim"),
        ),
        (
            "a bare wait outlives a question answered after it",
            vec![
                (field("alice".into()), 2_000),
                (add_kim.clone(), 3_000),
                (lift_kim.clone(), 4_000),
            ],
            Some("alice"),
        ),
        (
            "an answered question leaves nothing",
            vec![(add_kim, 3_000), (lift_kim, 4_000)],
            None,
        ),
    ];
    for (case, ops, expected) in cases {
        for order in orders(ops.len()) {
            let dir = TempDir::new();
            let store = open(&dir.db(), &ManualClock::at(1_000));
            let issue = Uuid::now_v7();
            let create = remote_op(7, issue, &Change::Create, Hlc::new(1_000, 0), 0);
            insert_acked(&store, &create, 1, 9_000);
            for (seq, at) in (2..).zip(&order) {
                let (change, ms) = &ops[*at];
                let mut op = remote_op(7, issue, change, Hlc::new(*ms, 0), 1);
                // The lift names kim's Gate, so kim's add keeps its id.
                if matches!(change, Change::AddGate { .. }) {
                    op.op_id = kim.op_id;
                }
                insert_acked(&store, &op, seq, 9_000);
            }
            let mut store = store;
            store.rebuild().unwrap();
            assert_eq!(
                waiting_on(&store, issue).as_deref(),
                expected,
                "{case}, acknowledged in order {order:?}"
            );
        }
    }
}

/// Every order of `0..n`.
fn orders(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut all = Vec::new();
    for rest in orders(n - 1) {
        for at in 0..=rest.len() {
            let mut order = rest.clone();
            order.insert(at, n - 1);
            all.push(order);
        }
    }
    all
}

fn write(store: &mut Store, issue: Uuid, change: Change) -> Uuid {
    unpassed(store.append(draft(issue, change)).unwrap()).op_id
}

fn timer(store: &mut Store, issue: Uuid, until_ms: i64) -> Uuid {
    write(
        store,
        issue,
        Change::AddGate {
            gate: Gate::Timer { until_ms },
        },
    )
}

fn ready(store: &Store) -> Vec<Uuid> {
    store
        .ready()
        .unwrap()
        .into_iter()
        .map(|ready| ready.issue)
        .collect()
}

fn blocked(store: &Store) -> Vec<Uuid> {
    store.find("is:blocked", Context { me: None }).unwrap()
}

#[test]
fn a_timer_holds_its_issue_back_until_its_time() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let gated = new_issue(&mut store);
    let free = new_issue(&mut store);
    timer(&mut store, gated, 5_000);
    assert_eq!(ready(&store), [free]);
    assert_eq!(blocked(&store), [gated]);
    assert!(store.gates(gated).unwrap()[0].holds);

    clock.set(5_000);
    assert_eq!(ready(&store).len(), 2, "nothing is written when it passes");
    assert_eq!(blocked(&store), Vec::<Uuid>::new());
    assert!(!store.gates(gated).unwrap()[0].holds);
}

#[test]
fn a_lifted_gate_holds_nothing_and_undo_puts_it_back() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    let gate = timer(&mut store, issue, 9_000);
    let lift = write(&mut store, issue, Change::LiftGate { gate, lifted: true });
    assert_eq!(ready(&store), [issue]);
    assert_eq!(store.gates(issue).unwrap(), []);

    unpassed(store.undo(&jace(), lift).unwrap().1);
    assert_eq!(ready(&store), Vec::<Uuid>::new());
    unpassed(store.undo(&jace(), gate).unwrap().1);
    assert_eq!(ready(&store), [issue], "undoing the add lifts the Gate");
}

#[test]
fn a_lift_names_a_gate_on_its_own_issue() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    let other = new_issue(&mut store);
    let gate = timer(&mut store, issue, 9_000);
    let err = store
        .append(draft(other, Change::LiftGate { gate, lifted: true }))
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err:?}");
}

#[test]
fn gates_survive_a_rebuild() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    let lifted = timer(&mut store, issue, 9_000);
    write(
        &mut store,
        issue,
        Change::LiftGate {
            gate: lifted,
            lifted: true,
        },
    );
    let kept = timer(&mut store, issue, 8_000);
    let before = store.gates(issue).unwrap();
    assert_eq!(store.rebuild().unwrap(), 0);
    assert_eq!(store.gates(issue).unwrap(), before);
    assert_eq!(
        before.iter().map(|gate| gate.id).collect::<Vec<_>>(),
        [kept]
    );
}

#[test]
fn a_finished_or_archived_issue_is_not_blocked_by_its_gate() {
    for (field, value) in [
        ("status", serde_json::json!("done")),
        ("archived", serde_json::json!(true)),
    ] {
        let dir = TempDir::new();
        let mut store = open(&dir.db(), &ManualClock::at(1_000));
        let issue = new_issue(&mut store);
        timer(&mut store, issue, 9_000);
        assert!(store.holding_gates().unwrap().contains_key(&issue));
        write(&mut store, issue, crate::support::set_field(field, value));
        let blocked = |filter: &str| store.find(filter, Context { me: None }).unwrap();
        assert_eq!(
            blocked("is:blocked archived:true,false"),
            Vec::<Uuid>::new()
        );
        assert_eq!(blocked("-is:blocked archived:true,false"), [issue]);
        assert!(store.holding_gates().unwrap().is_empty(), "{field}");
    }
}

fn waiting_on(store: &Store, issue: Uuid) -> Option<String> {
    store
        .issue(issue)
        .unwrap()
        .unwrap()
        .waiting_on()
        .map(str::to_owned)
}

#[test]
fn a_question_names_its_person_trimmed_and_a_timer_needs_a_real_time() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    write(
        &mut store,
        issue,
        Change::AddGate {
            gate: Gate::Human { of: " kim ".into() },
        },
    );
    assert_eq!(waiting_on(&store, issue).as_deref(), Some("kim"));
    for until_ms in [0, -5] {
        let err = store
            .append(draft(
                issue,
                Change::AddGate {
                    gate: Gate::Timer { until_ms },
                },
            ))
            .unwrap_err();
        assert!(matches!(err, StoreError::Invalid { .. }), "{err:?}");
    }
}

#[test]
fn a_winning_wait_missing_from_the_log_is_corrupt_not_no_wait() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    write(
        &mut store,
        issue,
        crate::support::set_field("waiting_on", "kim".into()),
    );
    store
        .connection()
        .execute(
            "UPDATE field_versions SET op_id = ?1 WHERE field = 'waiting_on'",
            [Uuid::nil().as_bytes()],
        )
        .unwrap();
    let err = store
        .append(draft(
            issue,
            Change::AddGate {
                gate: Gate::Timer { until_ms: 9_000 },
            },
        ))
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::Corrupt(why) if why.contains("is not in the log")),
        "{err:?}"
    );
}

/// Two questions can be open at once, after a sync or an undo; an answer or
/// a finish settles them all.
#[test]
fn an_answer_or_a_finish_settles_every_open_question() {
    for finish in [false, true] {
        let dir = TempDir::new();
        let mut store = open(&dir.db(), &ManualClock::at(1_000));
        let issue = new_issue(&mut store);
        store
            .ask(&jace(), issue, "Which?", &[], "kim", None)
            .unwrap();
        write(
            &mut store,
            issue,
            Change::AddGate {
                gate: Gate::Human { of: "lee".into() },
            },
        );
        assert_eq!(store.gates(issue).unwrap().len(), 2);
        if finish {
            let done = vec![draft(
                issue,
                crate::support::set_field("status", "done".into()),
            )];
            let unguarded = (false, &tm_store::WriteOptions::default());
            unpassed(
                store
                    .finish(&jace(), (crate::support::PROJECT, issue), done, unguarded)
                    .unwrap(),
            );
        } else {
            let question = store.open_question(issue).unwrap().unwrap().id;
            store.answer(&jace(), issue, question, "this").unwrap();
        }
        assert_eq!(store.gates(issue).unwrap(), [], "finish: {finish}");
        assert_eq!(waiting_on(&store, issue), None, "finish: {finish}");
    }
}

#[test]
fn a_question_is_a_human_gate_whose_wait_is_waiting_on() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    let asked = store
        .ask(&jace(), issue, "Which?", &[], "kim", None)
        .unwrap();
    let gates = store.gates(issue).unwrap();
    assert_eq!(gates[0].gate, Gate::Human { of: "kim".into() });
    assert_eq!(waiting_on(&store, issue).as_deref(), Some("kim"));
    assert_eq!(blocked(&store), [issue]);
    assert_eq!(ready(&store), Vec::<Uuid>::new());

    let question = store.open_question(issue).unwrap().unwrap().id;
    let answered = store.answer(&jace(), issue, question, "this").unwrap();
    assert_eq!(store.gates(issue).unwrap(), []);
    assert_eq!(waiting_on(&store, issue), None);
    assert_eq!(ready(&store), [issue]);
    assert_eq!(store.rebuild().unwrap(), 0);
    assert_eq!(waiting_on(&store, issue), None, "the same after a rebuild");

    unpassed(store.undo(&jace(), answered[0].op_id).unwrap().1);
    assert_eq!(waiting_on(&store, issue).as_deref(), Some("kim"));
    unpassed(store.undo(&jace(), asked[0].op_id).unwrap().1);
    assert_eq!(
        waiting_on(&store, issue),
        None,
        "undoing the question lifts it"
    );
}

/// A question a tm before Gates asked wrote `waiting_on` itself; answering
/// it clears the field, as that tm did.
#[test]
fn a_wait_written_before_gates_is_answered_as_before() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    unpassed(
        store
            .append_all(vec![
                draft(
                    issue,
                    Change::Ask {
                        body: "Which?".into(),
                        options: Vec::new(),
                    },
                ),
                draft(issue, crate::support::set_field("waiting_on", "kim".into())),
            ])
            .unwrap(),
    );
    assert_eq!(waiting_on(&store, issue).as_deref(), Some("kim"));
    assert_eq!(store.gates(issue).unwrap(), []);
    assert_eq!(ready(&store), Vec::<Uuid>::new());

    let question = store.open_question(issue).unwrap().unwrap().id;
    store.answer(&jace(), issue, question, "this").unwrap();
    assert_eq!(waiting_on(&store, issue), None);
    assert_eq!(ready(&store), [issue]);
}
