//! The ready queue: which Issues it holds, in what order, and what each would
//! unblock.

use std::collections::BTreeMap;

use serde_json::json;
use tm_core::Scheme;
use tm_core::filter::Context;
use tm_core::link::{Defined, Readiness};
use tm_store::{PassedOver, Ready, Store, StoreError};
use uuid::Uuid;

use crate::support::{
    ManualClock, PROJECT, TempDir, claude, draft, jace, new_issue, open, scheme, set_field,
    unpassed,
};

fn set(store: &mut Store, issue: Uuid, field: &str, value: serde_json::Value) {
    unpassed(store.append(draft(issue, set_field(field, value))).unwrap());
}

fn blocks(store: &mut Store, from: Uuid, to: Uuid) {
    store.link(&jace(), "blocks", from, to).unwrap();
}

fn queue(store: &Store) -> Vec<Uuid> {
    store
        .ready()
        .unwrap()
        .into_iter()
        .map(|ready| ready.issue)
        .collect()
}

#[test]
fn only_unclaimed_unarchived_todo_work_is_ready() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let todo = new_issue(&mut store);
    let mut others = Vec::new();
    for (field, value) in [
        ("status", json!("triage")),
        ("status", json!("in_progress")),
        ("status", json!("done")),
        ("status", json!("cancelled")),
        ("archived", json!(true)),
    ] {
        let issue = new_issue(&mut store);
        set(&mut store, issue, field, value);
        others.push(issue);
    }
    let claimed = new_issue(&mut store);
    store.take(&claude(), claimed, None).unwrap();
    assert_eq!(queue(&store), [todo]);
}

#[test]
fn an_issue_whose_claim_lapsed_is_ready_again() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let issue = new_issue(&mut store);
    let claim = store.take(&claude(), issue, Some(60_000)).unwrap();
    clock.set(claim.expires_ms.unwrap() - 1);
    assert_eq!(queue(&store), Vec::<Uuid>::new());
    clock.advance(1);
    assert_eq!(queue(&store), [issue]);
}

#[test]
fn an_open_blocker_holds_an_issue_back_and_a_closed_one_does_not() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let held = new_issue(&mut store);
    let blocker = new_issue(&mut store);
    blocks(&mut store, blocker, held);
    assert_eq!(queue(&store), [blocker]);

    set(&mut store, blocker, "status", json!("in_progress"));
    assert_eq!(
        queue(&store),
        Vec::<Uuid>::new(),
        "an active blocker still blocks"
    );
    for status in ["done", "cancelled"] {
        set(&mut store, blocker, "status", json!(status));
        assert_eq!(queue(&store), [held], "{status}");
    }
    set(&mut store, blocker, "status", json!("todo"));
    set(&mut store, blocker, "archived", json!(true));
    assert_eq!(queue(&store), [held], "an archived blocker is gone");
}

#[test]
fn the_queue_is_most_urgent_first_then_oldest() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let mut made = Vec::new();
    for (ms, priority) in [
        (1, "none"),
        (2, "low"),
        (3, "urgent"),
        (4, "low"),
        (5, "high"),
    ] {
        clock.set(1_000 + ms);
        let issue = new_issue(&mut store);
        set(&mut store, issue, "priority", json!(priority));
        made.push(issue);
    }
    assert_eq!(queue(&store), [made[2], made[4], made[1], made[3], made[0]]);
}

#[test]
fn each_issue_names_what_it_alone_holds_back() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let a = new_issue(&mut store);
    let b = new_issue(&mut store);
    let only_a = new_issue(&mut store);
    let both = new_issue(&mut store);
    let finished = new_issue(&mut store);
    blocks(&mut store, a, only_a);
    blocks(&mut store, a, both);
    blocks(&mut store, b, both);
    blocks(&mut store, a, finished);
    set(&mut store, finished, "status", json!("done"));

    let ready = store.ready().unwrap();
    assert_eq!(
        ready,
        [
            Ready {
                issue: a,
                unblocks: vec![only_a],
                via: [(only_a, "blocks".to_owned())].into_iter().collect(),
            },
            Ready {
                issue: b,
                unblocks: vec![],
                via: BTreeMap::new(),
            },
        ]
    );
}

/// Whether `tm next` passes `issue` over as blocked.
fn passed_over_blocked(store: &Store, issue: Uuid) -> bool {
    store.eligibility(&[issue]).unwrap()[0]
        .passed_over
        .contains(&PassedOver::Blocked)
}

/// The built-in Scheme with `waits_for`, a defined type of `readiness`.
fn with_waits_for(readiness: Readiness) -> Scheme {
    let mut scheme = Scheme::built_in();
    scheme.link_types.push(Defined {
        id: "waits_for".into(),
        outward: "is waited for by".into(),
        inward: "waits for".into(),
        readiness,
    });
    scheme
}

#[test]
fn a_defined_blocks_type_holds_an_issue_back_wherever_blocks_does() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock).with_scheme(with_waits_for(Readiness::Blocks));
    let held = new_issue(&mut store);
    let blocker = new_issue(&mut store);
    store.link(&jace(), "waits_for", blocker, held).unwrap();
    assert_eq!(queue(&store), [blocker]);
    assert_eq!(
        store.ready().unwrap()[0].unblocks,
        [held],
        "what it unblocks counts the type"
    );
    let find = |store: &Store, filter: &str| store.find(filter, Context { me: None }).unwrap();
    assert_eq!(find(&store, "is:blocked"), [held]);
    assert_eq!(find(&store, &format!("blocked_by:{blocker}")), [held]);
    assert_eq!(find(&store, &format!("blocking:{held}")), [blocker]);
    assert_eq!(
        store.open_blockers(&[held]).unwrap(),
        [(held, vec![blocker])].into_iter().collect()
    );

    let store = open(&dir.db(), &clock).with_scheme(with_waits_for(Readiness::None));
    assert_eq!(
        queue(&store),
        [held, blocker],
        "readiness is read, not stored"
    );
    assert_eq!(find(&store, "is:blocked"), Vec::<Uuid>::new());
}

#[test]
fn a_cycle_through_any_mix_of_holding_types_is_refused() {
    let dir = TempDir::new();
    let mut store =
        open(&dir.db(), &ManualClock::at(1_000)).with_scheme(with_waits_for(Readiness::Blocks));
    let (a, b, c) = (
        new_issue(&mut store),
        new_issue(&mut store),
        new_issue(&mut store),
    );
    blocks(&mut store, a, b);
    store.link(&jace(), "waits_for", b, c).unwrap();
    let err = store.link(&jace(), "blocks", c, a).unwrap_err();
    let StoreError::Cycle { relation, path } = err else {
        panic!("{err}");
    };
    assert_eq!(relation, "blocks");
    assert!(path.iter().map(|issue| issue.id).eq([c, a, b, c]));
    let err = store.link(&jace(), "waits_for", c, a).unwrap_err();
    assert!(
        matches!(&err, StoreError::Cycle { relation, .. } if relation == "waits_for"),
        "{err}"
    );
}

#[test]
fn waiting_for_children_holds_an_issue_back_until_its_source_and_all_below_finish() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000))
        .with_scheme(with_waits_for(Readiness::WaitsForChildren));
    let (epic, child, grandchild, held) = (
        new_issue(&mut store),
        new_issue(&mut store),
        new_issue(&mut store),
        new_issue(&mut store),
    );
    set(&mut store, child, "parent", json!(epic.to_string()));
    set(&mut store, grandchild, "parent", json!(child.to_string()));
    store.link(&jace(), "waits_for", epic, held).unwrap();
    assert!(!queue(&store).contains(&held));
    let find = |store: &Store, filter: &str| store.find(filter, Context { me: None }).unwrap();
    assert_eq!(find(&store, "is:blocked"), [held]);
    assert_eq!(
        store.open_blockers(&[held]).unwrap()[&held],
        {
            let mut holders = vec![epic, child, grandchild];
            holders.sort();
            holders
        },
        "every open Issue in the subtree holds it back"
    );
    for (finished, ready) in [(epic, false), (child, false), (grandchild, true)] {
        set(&mut store, finished, "status", json!("done"));
        assert_eq!(queue(&store).contains(&held), ready, "{finished}");
        assert_eq!(
            passed_over_blocked(&store, held),
            !ready,
            "tm next: {finished}"
        );
    }
    assert_eq!(find(&store, &format!("blocked_by:{epic}")), [held]);
    assert_eq!(
        find(&store, &format!("blocked_by:{grandchild}")),
        [held],
        "an Issue below the source holds it as the marker says"
    );
    let mut holders = find(&store, &format!("blocking:{held}"));
    holders.sort();
    assert_eq!(holders, {
        let mut all = vec![epic, child, grandchild];
        all.sort();
        all
    });
}

#[test]
fn a_cycle_through_a_subtree_is_refused_from_a_link_or_a_parent() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000))
        .with_scheme(with_waits_for(Readiness::WaitsForChildren));
    let (epic, child, other) = (
        new_issue(&mut store),
        new_issue(&mut store),
        new_issue(&mut store),
    );
    set(&mut store, child, "parent", json!(epic.to_string()));
    blocks(&mut store, other, child);
    let err = store.link(&jace(), "waits_for", epic, other).unwrap_err();
    let StoreError::Cycle { relation, path } = err else {
        panic!("{err}");
    };
    assert_eq!(relation, "waits_for");
    assert!(
        path.iter().map(|issue| issue.id).eq([child, other, child]),
        "the cycle runs through the child, not the source"
    );

    let (source, waiting, moved) = (
        new_issue(&mut store),
        new_issue(&mut store),
        new_issue(&mut store),
    );
    store.link(&jace(), "waits_for", source, waiting).unwrap();
    blocks(&mut store, waiting, moved);
    let err = store
        .append(draft(moved, set_field("parent", json!(source.to_string()))))
        .unwrap_err();
    let StoreError::Cycle { relation, path } = err else {
        panic!("{err}");
    };
    assert_eq!(
        relation, "waits_for",
        "below the source, it would hold up what it waits on"
    );
    assert!(
        path.iter()
            .map(|issue| issue.id)
            .eq([moved, waiting, moved])
    );
    let err = store
        .append(draft(
            waiting,
            set_field("parent", json!(source.to_string())),
        ))
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::Cycle { path, .. } if path.len() == 2),
        "below its own source, the target would wait on itself: {err}"
    );
}

#[test]
fn a_fallback_waits_until_its_source_is_cancelled() {
    let dir = TempDir::new();
    let mut store =
        open(&dir.db(), &ManualClock::at(1_000)).with_scheme(with_waits_for(Readiness::OnFailure));
    let (plan, fallback) = (new_issue(&mut store), new_issue(&mut store));
    store.link(&jace(), "waits_for", plan, fallback).unwrap();
    blocks(&mut store, plan, fallback);
    assert_eq!(
        store.ready().unwrap()[0].via[&fallback],
        "waits_for",
        "held by blocks too, the fallback is named, since only cancelling releases it"
    );
    let find = |store: &Store, filter: &str| store.find(filter, Context { me: None }).unwrap();
    for (status, ready) in [
        ("todo", false),
        ("in_progress", false),
        ("done", false),
        ("cancelled", true),
    ] {
        set(&mut store, plan, "status", json!(status));
        assert_eq!(queue(&store).contains(&fallback), ready, "{status}");
        assert_eq!(
            passed_over_blocked(&store, fallback),
            !ready,
            "tm next: {status}"
        );
        assert_eq!(find(&store, "is:blocked").is_empty(), ready, "{status}");
    }
    set(&mut store, plan, "status", json!("done"));
    assert_eq!(
        store.open_blockers(&[fallback]).unwrap()[&fallback],
        [plan],
        "a source that succeeded still holds its fallback"
    );
    set(&mut store, plan, "archived", json!(true));
    assert!(
        !queue(&store).contains(&fallback),
        "archiving a source that succeeded is no failure"
    );
    let err = store.link(&jace(), "blocks", fallback, plan).unwrap_err();
    assert!(matches!(err, StoreError::Cycle { .. }), "{err}");
}

#[test]
fn a_scheme_that_makes_held_links_a_cycle_leaves_the_queue_finite() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock).with_scheme(with_waits_for(Readiness::None));
    let (a, b, free) = (
        new_issue(&mut store),
        new_issue(&mut store),
        new_issue(&mut store),
    );
    blocks(&mut store, a, b);
    store.link(&jace(), "waits_for", b, a).unwrap();
    let store = open(&dir.db(), &clock).with_scheme(with_waits_for(Readiness::Blocks));
    assert_eq!(queue(&store), [free]);
}

#[test]
fn a_blocking_cycle_left_by_a_merge_drops_both_without_looping() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let a = new_issue(&mut store);
    let b = new_issue(&mut store);
    let free = new_issue(&mut store);
    blocks(&mut store, a, b);
    // `link` refuses the closing Link, so write it as a merge would leave it.
    store
        .connection()
        .execute(
            "INSERT INTO links (type, src, dst) VALUES ('blocks', ?1, ?2)",
            [b.as_bytes(), a.as_bytes()],
        )
        .unwrap();
    assert_eq!(queue(&store), [free]);
}

#[test]
fn a_projects_queue_holds_its_issues_and_what_they_unblock_anywhere() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let (web, _) = store.create_project(&jace(), "WEB", "Web").unwrap();
    let here = new_issue(&mut store);
    let (there, _) = store.create_issue(&jace(), web, "task", "t").unwrap();
    let (held, _) = store.create_issue(&jace(), web, "task", "t").unwrap();
    blocks(&mut store, here, held);
    let in_project = |project| {
        let ready = store.ready_in(Some(project)).unwrap();
        ready
            .into_iter()
            .map(|r| (r.issue, r.unblocks))
            .collect::<Vec<_>>()
    };
    assert_eq!(in_project(PROJECT), [(here, vec![held])]);
    assert_eq!(in_project(web), [(there, Vec::new())]);
    let every: Vec<Uuid> = store
        .ready_in(None)
        .unwrap()
        .into_iter()
        .map(|r| r.issue)
        .collect();
    assert_eq!(every, queue(&store));
    assert_eq!(every.len(), 2, "{every:?}");
}

#[test]
fn an_issue_its_workflow_cannot_start_leaves_the_queue_and_its_ids() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    assert_eq!(store.queue_in(None).unwrap().ready, [issue]);

    // todo leads only to cancelled, so no active Status can be reached.
    let mut stuck = scheme();
    stuck.workflows[0].transitions = tm_core::scheme::Transitions::Listed(
        [("todo".to_owned(), vec!["cancelled".to_owned()])].into(),
    );
    let store = store.with_scheme(stuck);
    assert_eq!(store.queue_in(None).unwrap().ready, Vec::<Uuid>::new());
    assert_eq!(queue(&store), Vec::<Uuid>::new());
}

#[test]
fn a_project_renamed_to_a_key_awaiting_its_scheme_is_judged_by_it() {
    let dir = TempDir::new();
    let mut stuck = scheme();
    stuck.workflows[0].transitions = tm_core::scheme::Transitions::Listed(
        [("todo".to_owned(), vec!["cancelled".to_owned()])].into(),
    );
    let base = std::sync::Arc::new(scheme());
    let unheld = BTreeMap::from([("kern".to_owned(), stuck.into())]);
    let schemes = tm_store::Schemes::new(base.clone(), base, BTreeMap::default(), unheld);
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_schemes(schemes);
    let issue = new_issue(&mut store);
    assert_eq!(store.queue_in(None).unwrap().ready, [issue]);

    store
        .rename_project(&jace(), PROJECT, Some("KERN"), None)
        .unwrap();
    assert_eq!(store.queue_in(None).unwrap().ready, Vec::<Uuid>::new());
    assert_eq!(queue(&store), Vec::<Uuid>::new());
}
