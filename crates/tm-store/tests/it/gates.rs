//! Gates: a timer holds its Issue back until its time, read against the
//! clock, or until it is lifted (ADR 0023).

use tm_core::Change;
use tm_core::filter::Context;
use tm_core::gate::Gate;
use tm_store::{Store, StoreError};
use uuid::Uuid;

use crate::support::{ManualClock, TempDir, draft, jace, new_issue, open, unpassed};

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
