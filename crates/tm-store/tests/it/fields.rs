//! Each kind of field: what the Scheme check accepts, and how it reads back.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tm_core::scheme::{Field, FieldType, Parents};
use tm_core::violation::Violation;
use tm_core::{Change, Hlc};
use tm_store::{Store, StoreError};
use uuid::Uuid;

use crate::support::{
    ManualClock, TempDir, draft, field, insert_acked, jace, key, new_issue, open, remote_op,
    scheme, set_field, unpassed,
};
use crate::support::{OTHER, PROJECT};

fn add(field: &str, elem: &str) -> Change {
    Change::Add {
        field: field.into(),
        label: String::new(),
        elem: elem.into(),
        elem_label: None,
    }
}

fn remove(field: &str, elem: &str) -> Change {
    Change::Remove {
        field: field.into(),
        label: String::new(),
        elem: elem.into(),
        elem_label: None,
    }
}

fn set(store: &mut Store, issue: Uuid, name: &str, value: Value) -> Result<(), StoreError> {
    store
        .append(draft(issue, set_field(name, value)))
        .map(|_| ())
}

#[test]
fn dates_and_timestamps_must_parse() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    set(&mut store, issue, "due", json!("2026-10-17")).unwrap();
    set(&mut store, issue, "seen", json!("2026-10-17T12:00:00Z")).unwrap();
    for (name, bad) in [
        ("due", "17/10/2026"),
        ("due", "20261017"),
        ("due", "2026-10-17T00:00"),
        ("seen", "yesterday"),
    ] {
        let err = set(&mut store, issue, name, json!(bad)).unwrap_err();
        assert!(matches!(err, StoreError::Invalid { .. }), "{name}: {err}");
    }
    assert_eq!(field(&store, issue, "due"), Some(json!("2026-10-17")));
}

#[test]
fn booleans_and_whole_numbers_read_back_as_written() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    set(&mut store, issue, "flag", json!(true)).unwrap();
    set(&mut store, issue, "area", json!(3)).unwrap();
    assert_eq!(field(&store, issue, "flag"), Some(json!(true)));
    assert_eq!(field(&store, issue, "area"), Some(json!(3)));
    set(&mut store, issue, "area", json!(2.5)).unwrap();
    assert_eq!(field(&store, issue, "area"), Some(json!(2.5)));
}

#[test]
fn issues_read_together_keep_their_order_and_their_own_values() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let a = new_issue(&mut store);
    let b = new_issue(&mut store);
    let c = new_issue(&mut store);
    set(&mut store, a, "area", json!(3)).unwrap();
    set(&mut store, a, "flag", json!(true)).unwrap();
    unpassed(store.append(draft(a, add("labels", "x"))).unwrap());
    unpassed(store.append(draft(b, add("labels", "y"))).unwrap());
    store
        .connection()
        .execute(
            "UPDATE keys SET provisional = 1 WHERE issue_id = ?1",
            [c.as_bytes()],
        )
        .unwrap();

    let views = store.issues(&[c, Uuid::now_v7(), a, b]).unwrap();
    let ids: Vec<Uuid> = views.iter().map(|view| view.id).collect();
    assert_eq!(ids, [c, a, b]);
    let keys: Vec<Option<&str>> = views.iter().map(|view| view.key.as_deref()).collect();
    assert_eq!(
        keys,
        [None, Some("CPL-1"), Some("CPL-2")],
        "a provisional Key is no Key"
    );
    let (c, a, b) = (&views[0], &views[1], &views[2]);
    assert_eq!(a.fields.get("area"), Some(&json!(3)));
    assert_eq!(a.fields.get("flag"), Some(&json!(true)));
    assert_eq!(b.fields.get("area"), None);
    let labels = |view: &tm_store::IssueView| {
        view.sets
            .get("labels")
            .map(|set| set.keys().cloned().collect::<Vec<_>>())
    };
    assert_eq!(labels(a), Some(vec!["x".to_owned()]));
    assert_eq!(labels(b), Some(vec!["y".to_owned()]));
    assert_eq!(labels(c), None);
    assert_eq!(store.issues(&[]).unwrap(), []);
    let twice: Vec<Uuid> = store
        .issues(&[a.id, b.id, a.id])
        .unwrap()
        .iter()
        .map(|view| view.id)
        .collect();
    assert_eq!(twice, [a.id, b.id, a.id]);
}

#[test]
fn integers_an_f64_cannot_hold_exactly_are_refused() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    set(&mut store, issue, "area", json!(1_u64 << 53)).unwrap();
    let rounds_to_the_limit: Value = serde_json::from_str("9007199254740993e0").unwrap();
    for too_large in [
        json!((1_u64 << 53) + 1),
        json!(1e16),
        json!(-1e16),
        rounds_to_the_limit,
    ] {
        let err = set(&mut store, issue, "area", too_large.clone()).unwrap_err();
        assert!(
            matches!(err, StoreError::Invalid { .. }),
            "{too_large}: {err}"
        );
    }
}

#[test]
fn multi_select_elements_must_be_options_and_carry_their_label() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    let op = unpassed(store.append(draft(issue, add("tags", "x"))).unwrap());
    let Change::Add { elem_label, .. } = op.change().unwrap() else {
        panic!("not an add");
    };
    assert_eq!(elem_label.as_deref(), Some("Ex"));
    let err = store.append(draft(issue, add("tags", "z"))).unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");
    let sets = store.issue(issue).unwrap().unwrap().sets;
    assert_eq!(sets["tags"]["x"], "Ex");
}

#[test]
fn labels_show_the_spelling_they_were_added_with() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    unpassed(store.append(draft(issue, add("labels", "Bug"))).unwrap());
    unpassed(store.append(draft(issue, add("labels", "ui"))).unwrap());
    let sets = store.issue(issue).unwrap().unwrap().sets;
    assert_eq!(sets["labels"]["bug"], "Bug");
    assert_eq!(sets["labels"]["ui"], "ui");
    unpassed(store.append(draft(issue, remove("labels", "BUG"))).unwrap());
    let sets = store.issue(issue).unwrap().unwrap().sets;
    assert!(!sets["labels"].contains_key("bug"));
}

#[test]
fn empty_labels_and_control_characters_are_refused() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    for bad in ["", "   ", "a\nb", "tab\there"] {
        let err = store.append(draft(issue, add("labels", bad))).unwrap_err();
        assert!(matches!(err, StoreError::Invalid { .. }), "{bad:?}: {err}");
    }
}

#[test]
fn a_parent_must_be_another_existing_issue() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let parent = new_issue(&mut store);
    let child = new_issue(&mut store);
    set(&mut store, child, "parent", json!(parent.to_string())).unwrap();
    assert_eq!(
        field(&store, child, "parent"),
        Some(json!(parent.to_string()))
    );
    let err = set(
        &mut store,
        child,
        "parent",
        json!(Uuid::now_v7().to_string()),
    )
    .unwrap_err();
    assert!(matches!(err, StoreError::UnknownIssue(_)), "{err}");
}

#[test]
fn a_parent_that_closes_a_cycle_is_refused() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let [a, b, c, d] = [(); 4].map(|()| new_issue(&mut store));
    set(&mut store, b, "parent", json!(a.to_string())).unwrap();
    set(&mut store, c, "parent", json!(b.to_string())).unwrap();
    let err = set(&mut store, a, "parent", json!(c.to_string())).unwrap_err();
    let StoreError::Cycle { relation, path } = err else {
        panic!("{err}");
    };
    assert_eq!(relation, "parent");
    let ids: Vec<Uuid> = path.iter().map(|issue| issue.id).collect();
    assert_eq!(ids, [a, c, b, a]);
    let named: Vec<String> = path.iter().map(ToString::to_string).collect();
    assert_eq!(named, [a, c, b, a].map(|id| key(&store, id)), "by Key");
    assert_eq!(field(&store, a, "parent"), None);
    set(&mut store, a, "parent", json!(d.to_string())).unwrap();
    set(&mut store, c, "parent", json!(d.to_string())).unwrap();
}

#[test]
fn a_parent_cycle_built_within_one_batch_is_refused() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let [a, b] = [(); 2].map(|()| new_issue(&mut store));
    let err = store
        .append_all(vec![
            draft(b, set_field("parent", json!(a.to_string()))),
            draft(a, set_field("parent", json!(b.to_string()))),
        ])
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::Cycle { path, .. }
            if path.iter().map(|issue| issue.id).eq([a, b, a])),
        "{err}"
    );
    assert_eq!(field(&store, b, "parent"), None, "the batch rolled back");
}

#[test]
fn a_parent_cycle_from_a_merge_is_kept_and_writes_still_finish() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let [a, b] = [Uuid::now_v7(), Uuid::now_v7()];
    let ops = [
        (a, Change::Create),
        (b, Change::Create),
        (a, set_field("parent", json!(b.to_string()))),
        (b, set_field("parent", json!(a.to_string()))),
    ];
    for (seq, (issue, change)) in (1..).zip(ops) {
        let op = remote_op(7, issue, &change, Hlc::new(1_000 + seq, 0), 0);
        insert_acked(&store, &op, i64::try_from(seq).unwrap(), 2_000);
    }
    assert_eq!(store.rebuild().unwrap(), 0);
    assert_eq!(field(&store, a, "parent"), Some(json!(b.to_string())));
    assert_eq!(field(&store, b, "parent"), Some(json!(a.to_string())));
    let child = new_issue(&mut store);
    set(&mut store, child, "parent", json!(a.to_string())).unwrap();
    set(&mut store, a, "title", json!("still editable")).unwrap();
}

#[test]
fn adding_a_held_label_or_removing_a_missing_one_is_logged() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    let remove = |elem: &str| Change::Remove {
        field: "labels".into(),
        label: String::new(),
        elem: elem.into(),
        elem_label: None,
    };
    unpassed(store.append(draft(issue, add("labels", "x"))).unwrap());
    unpassed(store.append(draft(issue, add("labels", "x"))).unwrap());
    unpassed(store.append(draft(issue, remove("x"))).unwrap());
    unpassed(store.append(draft(issue, remove("x"))).unwrap());
    let logged: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM ops WHERE field = 'labels'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(logged, 4);
    assert_eq!(field(&store, issue, "labels"), None);
}

#[test]
fn archiving_can_be_set_and_cleared() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = new_issue(&mut store);
    set(&mut store, issue, "archived", json!(true)).unwrap();
    assert_eq!(field(&store, issue, "archived"), Some(json!(true)));
    set(&mut store, issue, "archived", Value::Null).unwrap();
    assert_eq!(field(&store, issue, "archived"), Some(json!(false)));
}

#[test]
fn every_required_field_is_enforced() {
    let dir = TempDir::new();
    let mut required = scheme();
    let mut team = Field::custom("team", "Team", FieldType::Text, Vec::new());
    team.required = true;
    required.add_field(team).unwrap();
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(required);
    let err = store
        .create_issue(&jace(), PROJECT, "task", "t")
        .unwrap_err();
    let StoreError::MissingFields { issue, fields, .. } = err else {
        panic!("{err}");
    };
    assert_eq!(fields, ["team"]);
    assert_eq!(issue.key, None, "a refused create is given no Key");
}

#[test]
fn a_required_set_field_needs_an_element() {
    let dir = TempDir::new();
    let mut required = scheme();
    for field in &mut required.fields {
        if field.name == "labels" {
            field.required = true;
        }
    }
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(required);
    let err = store
        .create_issue(&jace(), PROJECT, "task", "t")
        .unwrap_err();
    let StoreError::MissingFields { fields, .. } = err else {
        panic!("{err}");
    };
    assert_eq!(fields, ["labels"]);
}

#[test]
fn clearing_the_type_in_a_batch_cannot_slip_a_status_past_the_new_workflow() {
    let dir = TempDir::new();
    let mut two_workflows = scheme();
    let mut bugs = two_workflows.workflows[0].clone();
    bugs.name = "bugs".into();
    bugs.statuses.retain(|status| status.id != "in_review");
    two_workflows.workflows.push(bugs);
    for issue_type in &mut two_workflows.types {
        if issue_type.id == "bug" {
            issue_type.workflow = "bugs".into();
        }
    }
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(two_workflows);
    let issue = new_issue(&mut store);
    set(&mut store, issue, "status", json!("in_review")).unwrap();
    let batch = vec![
        draft(issue, set_field("type", Value::Null)),
        draft(issue, set_field("type", json!("bug"))),
    ];
    let err = store.append_all(batch).unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");
    assert_eq!(field(&store, issue, "type"), Some(json!("task")));
}

#[test]
fn labels_logged_with_capitals_replay_lowercased() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let ops = [
        Change::Create,
        set_field("type", json!("task")),
        set_field("title", json!("t")),
        set_field("status", json!("todo")),
        add("labels", "Bug"),
    ];
    for (seq, change) in (1..).zip(&ops) {
        let op = remote_op(7, issue, change, Hlc::new(1_000, 0), 0);
        insert_acked(&store, &op, seq, 1_000);
    }
    assert_eq!(store.rebuild().unwrap(), 0);
    let sets = store.issue(issue).unwrap().unwrap().sets;
    assert_eq!(sets["labels"]["bug"], "Bug");
    unpassed(store.append(draft(issue, remove("labels", "bug"))).unwrap());
    assert!(
        !store
            .issue(issue)
            .unwrap()
            .unwrap()
            .sets
            .contains_key("labels")
    );
}

#[test]
fn values_the_scheme_stopped_defining_can_still_be_cleared() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let issue = {
        let mut store = open(&dir.db(), &clock);
        let issue = new_issue(&mut store);
        set(&mut store, issue, "area", json!(3)).unwrap();
        unpassed(store.append(draft(issue, add("tags", "x"))).unwrap());
        issue
    };
    let mut narrowed = scheme();
    narrowed.fields.retain(|field| field.name != "area");
    for field in &mut narrowed.fields {
        field.options.retain(|choice| choice.id != "x");
    }
    let mut store = open(&dir.db(), &clock).with_scheme(narrowed);
    set(&mut store, issue, "area", Value::Null).unwrap();
    unpassed(store.append(draft(issue, remove("tags", "x"))).unwrap());
    let view = store.issue(issue).unwrap().unwrap();
    assert!(!view.fields.contains_key("area"));
    assert!(!view.sets.contains_key("tags"));
    let err = set(&mut store, issue, "area", json!(4)).unwrap_err();
    assert!(matches!(err, StoreError::UnknownField { .. }), "{err}");
}

#[test]
fn an_issue_with_an_unknown_type_and_status_is_repaired_by_its_type() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let ops = [
        Change::Create,
        set_field("type", json!("feature")),
        set_field("title", json!("t")),
        set_field("status", json!("shipped")),
    ];
    for (seq, change) in (1..).zip(&ops) {
        let op = remote_op(7, issue, change, Hlc::new(1_000, 0), 0);
        insert_acked(&store, &op, seq, 1_000);
    }
    store.rebuild().unwrap();
    set(&mut store, issue, "type", json!("task")).unwrap();
    set(&mut store, issue, "status", json!("todo")).unwrap();
    assert_eq!(field(&store, issue, "status"), Some(json!("todo")));
}

#[test]
fn updated_never_moves_back_for_an_older_operation() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let ops = [
        (Change::Create, 1_000),
        (set_field("title", json!("late")), 9_000),
        (set_field("title", json!("early")), 2_000),
    ];
    for (seq, (change, ms)) in (1..).zip(&ops) {
        let op = remote_op(7, issue, change, Hlc::new(*ms, 0), 0);
        insert_acked(&store, &op, seq, 9_000);
    }
    store.rebuild().unwrap();
    assert_eq!(field(&store, issue, "updated"), Some(json!(9_000)));
}

#[test]
fn replay_records_operations_that_do_not_fit_instead_of_failing() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let issue = Uuid::now_v7();
    let created = [
        Change::Create,
        set_field("type", json!("task")),
        set_field("title", json!("t")),
        set_field("status", json!("todo")),
    ];
    let mut seq = 0;
    for change in &created {
        seq += 1;
        insert_acked(
            &store,
            &remote_op(7, issue, change, Hlc::new(1_000, 0), 0),
            seq,
            1_000,
        );
    }
    store.rebuild().unwrap();
    let before = store.issue(issue).unwrap().unwrap();

    let at = |n| Hlc::new(2_000, n);
    let mut other_project = remote_op(7, issue, &set_field("title", json!("x")), at(4), 0);
    other_project.project = OTHER;
    let bad = [
        remote_op(7, issue, &set_field("reporter", json!("codex")), at(0), 0),
        remote_op(7, issue, &set_field("priority", json!("p0")), at(1), 0),
        remote_op(7, issue, &set_field("title", json!(5)), at(2), 0),
        remote_op(7, Uuid::now_v7(), &set_field("title", json!("x")), at(3), 0),
        other_project,
    ];
    for op in &bad {
        seq += 1;
        insert_acked(&store, op, seq, 2_000);
    }
    assert_eq!(store.rebuild().unwrap(), bad.len());

    let unapplied = store.unapplied().unwrap();
    let ids: Vec<Uuid> = unapplied.iter().map(|row| row.op_id).collect();
    assert_eq!(ids, bad.iter().map(|op| op.op_id).collect::<Vec<_>>());
    let reasons: Vec<String> = unapplied.into_iter().map(|row| row.reason).collect();
    let expected = [
        "is computed and cannot be set",
        "is not a priority level",
        "has the wrong value type",
        "does not exist",
        "belongs to Project 00000000-0000-0000-0000-000000000001",
    ];
    assert_eq!(reasons.len(), expected.len(), "{reasons:?}");
    for (reason, fragment) in reasons.iter().zip(expected) {
        assert!(reason.contains(fragment), "{reason:?} lacks {fragment:?}");
    }
    assert_eq!(store.issue(issue).unwrap().unwrap(), before);
}

#[test]
fn a_store_from_the_previous_projection_version_is_rebuilt() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let issue = {
        let mut store = open(&dir.db(), &clock);
        let issue = new_issue(&mut store);
        store
            .connection()
            .execute_batch(
                "PRAGMA user_version = 1; DELETE FROM field_versions; UPDATE issues SET title = NULL;",
            )
            .unwrap();
        issue
    };
    let store = open(&dir.db(), &clock);
    assert_eq!(field(&store, issue, "title"), Some(json!("t")));
}

fn bug_carries_area() -> tm_core::Scheme {
    let mut carried = scheme();
    let bug = carried.types.iter_mut().find(|t| t.id == "bug").unwrap();
    bug.fields = Some(vec!["area".into()]);
    carried
}

fn refusal(err: StoreError) -> (String, String, Vec<String>) {
    match err {
        StoreError::Invalid {
            field,
            reason,
            valid,
        } => (field, reason, valid),
        other => panic!("not a refusal: {other}"),
    }
}

#[test]
fn a_field_its_type_does_not_carry_is_not_set_on_an_issue() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(bug_carries_area());
    let (bug, _) = store.create_issue(&jace(), PROJECT, "bug", "b").unwrap();
    set(&mut store, bug, "area", json!(3)).unwrap();
    let (_, reason, _) = refusal(store.append(draft(bug, add("tags", "x"))).unwrap_err());
    assert_eq!(reason, "is not a field of type bug");
    let (field, reason, valid) = refusal(set(&mut store, bug, "tier", json!("gold")).unwrap_err());
    assert_eq!(
        (field.as_str(), reason.as_str()),
        ("tier", "is not a field of type bug")
    );
    assert!(valid.contains(&"area".to_owned()) && valid.contains(&"priority".to_owned()));
    assert!(!valid.contains(&"tier".to_owned()) && !valid.contains(&"key".to_owned()));
    unpassed(store.append(draft(bug, add("labels", "l"))).unwrap());

    let task = new_issue(&mut store);
    set(&mut store, task, "tier", json!("gold")).unwrap();
}

#[test]
fn a_value_its_type_stopped_carrying_reads_back_and_only_clears() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let (bug, other, third) = {
        let mut store = open(&dir.db(), &clock);
        let (bug, _) = store.create_issue(&jace(), PROJECT, "bug", "b").unwrap();
        set(&mut store, bug, "tier", json!("gold")).unwrap();
        unpassed(store.append(draft(bug, add("tags", "x"))).unwrap());
        let (third, _) = store.create_issue(&jace(), PROJECT, "bug", "c").unwrap();
        set(&mut store, third, "tier", json!("gold")).unwrap();
        (bug, new_issue(&mut store), third)
    };
    let mut store = open(&dir.db(), &clock).with_scheme(bug_carries_area());
    assert_eq!(field(&store, bug, "tier"), Some(json!("gold")));
    set(&mut store, bug, "area", json!(1)).unwrap();
    let (_, reason, _) = refusal(set(&mut store, bug, "tier", json!("free")).unwrap_err());
    assert_eq!(reason, "is not a field of type bug");
    let (named, reason, _) = refusal(store.append(draft(bug, add("tags", "y"))).unwrap_err());
    assert_eq!(
        (named.as_str(), reason.as_str()),
        ("tags", "is not a field of type bug")
    );
    set(&mut store, bug, "tier", Value::Null).unwrap();
    assert_eq!(field(&store, bug, "tier"), None);

    set(&mut store, other, "tier", json!("gold")).unwrap();
    let (field, reason, _) = refusal(set(&mut store, other, "type", json!("bug")).unwrap_err());
    assert_eq!(
        (field.as_str(), reason.as_str()),
        (
            "tier",
            "holds a value, and type bug does not carry it; clear it in the same change"
        )
    );
    unpassed(store.append(draft(other, add("tags", "x"))).unwrap());
    let (field, reason, _) = refusal(set(&mut store, other, "type", json!("bug")).unwrap_err());
    assert_eq!(
        (field.as_str(), reason.as_str()),
        (
            "tier",
            "holds a value, as does tags, and type bug carries none of them; clear them in the same change"
        )
    );
    set(&mut store, other, "due", json!("2026-10-17")).unwrap();
    set(&mut store, other, "flag", json!(true)).unwrap();
    let (_, reason, _) = refusal(set(&mut store, other, "type", json!("bug")).unwrap_err());
    assert_eq!(
        reason,
        "holds a value, as do tags, due and flag, and type bug carries none of them; clear them in the same change"
    );
    unpassed(
        store
            .append_all(vec![
                draft(other, set_field("type", json!("bug"))),
                draft(other, set_field("tier", Value::Null)),
                draft(other, remove("tags", "x")),
                draft(other, set_field("due", Value::Null)),
                draft(other, set_field("flag", Value::Null)),
            ])
            .unwrap(),
    );

    let retyped = unpassed(
        store
            .append(draft(third, set_field("type", json!("task"))))
            .unwrap(),
    );
    let (field, reason, _) = refusal(store.undo(&jace(), retyped.op_id).unwrap_err());
    assert_eq!(
        (field.as_str(), reason.as_str()),
        (
            "tier",
            "holds a value, and type bug, which this undo restores, does not carry it"
        )
    );
}

#[test]
fn a_field_redefined_between_one_value_and_several_still_holds_its_value() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let task = {
        let mut store = open(&dir.db(), &clock);
        let task = new_issue(&mut store);
        set(&mut store, task, "tier", json!("gold")).unwrap();
        unpassed(store.append(draft(task, add("tags", "x"))).unwrap());
        task
    };
    let mut redefined = bug_carries_area();
    for def in &mut redefined.fields {
        match def.name.as_str() {
            "tier" => def.field_type = FieldType::MultiSelect,
            "tags" => def.field_type = FieldType::SingleSelect,
            _ => {}
        }
    }
    let mut store = open(&dir.db(), &clock).with_scheme(redefined);
    let (named, reason, _) = refusal(set(&mut store, task, "type", json!("bug")).unwrap_err());
    assert_eq!(
        (named.as_str(), reason.as_str()),
        (
            "tier",
            "holds a value, as does tags, and type bug carries none of them; clear them in the same change"
        )
    );
    unpassed(
        store
            .append_all(vec![
                draft(task, set_field("type", json!("bug"))),
                draft(task, set_field("tier", Value::Null)),
                draft(task, remove("tags", "x")),
            ])
            .unwrap(),
    );
    assert_eq!(field(&store, task, "tier"), None);
    for name in ["tier", "labels"] {
        let (_, reason, _) = refusal(set(&mut store, task, name, Value::Null).unwrap_err());
        assert_eq!(reason, "holds several values; add or remove them", "{name}");
    }
}

#[test]
fn a_move_its_workflow_does_not_list_is_refused_but_undone_and_imported() {
    let dir = TempDir::new();
    let mut listed = scheme();
    listed.workflows[0].transitions = tm_core::scheme::Transitions::Listed(
        [
            (
                "todo".to_owned(),
                vec!["in_progress".to_owned(), "cancelled".to_owned()],
            ),
            ("done".to_owned(), Vec::new()),
        ]
        .into(),
    );
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(listed);
    let issue = new_issue(&mut store);
    let (named, reason, valid) =
        refusal(set(&mut store, issue, "status", json!("done")).unwrap_err());
    assert_eq!(
        (named.as_str(), reason.as_str()),
        ("status", "cannot go from todo to done")
    );
    assert_eq!(valid, ["in_progress", "cancelled"]);

    set(&mut store, issue, "status", json!("in_progress")).unwrap();
    let finished = unpassed(
        store
            .append(draft(issue, set_field("status", json!("done"))))
            .unwrap(),
    );
    let (_, reason, valid) = refusal(set(&mut store, issue, "status", json!("todo")).unwrap_err());
    assert_eq!(
        (reason.as_str(), valid.len()),
        ("cannot leave done, which its Workflow makes final", 0)
    );
    unpassed(store.undo(&jace(), finished.op_id).unwrap().1);
    assert_eq!(field(&store, issue, "status"), Some(json!("in_progress")));
    set(&mut store, issue, "status", json!("done")).unwrap();

    let provenance = tm_store::Provenance {
        source: "beads:a".into(),
        at: tm_store::WallTime {
            utc_ms: 1,
            offset_min: 0,
        },
    };
    store
        .append_imported(vec![(
            draft(issue, set_field("status", json!("todo"))),
            provenance.clone(),
        )])
        .unwrap();
    assert_eq!(field(&store, issue, "status"), Some(json!("todo")));
    let unknown = store
        .append_imported(vec![(
            draft(issue, set_field("status", json!("shipped"))),
            provenance,
        )])
        .unwrap_err();
    let (_, reason, _) = refusal(unknown);
    assert_eq!(reason, "shipped is not a Status of type task");
}

/// In progress and in review require area, done requires priority, and bug
/// carries no Scheme field.
fn requiring() -> tm_core::Scheme {
    let mut requiring = scheme();
    let statuses = &mut requiring.workflows[0].statuses;
    statuses[2].requires = vec!["area".into()];
    statuses[3].requires = vec!["area".into()];
    statuses[4].requires = vec!["priority".into()];
    let bug = requiring.types.iter_mut().find(|t| t.id == "bug").unwrap();
    bug.fields = Some(Vec::new());
    requiring
}

fn missing(err: StoreError) -> (Vec<String>, Option<String>) {
    match err {
        StoreError::MissingFields { fields, target, .. } => (fields, target),
        other => panic!("not missing fields: {other}"),
    }
}

fn imported(store: &mut Store, issue: Uuid, name: &str, value: Value) {
    let provenance = tm_store::Provenance {
        source: "beads:a".into(),
        at: tm_store::WallTime {
            utc_ms: 1,
            offset_min: 0,
        },
    };
    store
        .append_imported(vec![(draft(issue, set_field(name, value)), provenance)])
        .unwrap();
}

#[test]
fn a_field_the_scheme_requires_is_refused_with_those_the_status_does() {
    let dir = TempDir::new();
    let mut scheme = requiring();
    let tier = scheme.fields.iter_mut().find(|f| f.name == "tier").unwrap();
    tier.required = true;
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(scheme);
    let issue = store
        .create(
            &jace(),
            PROJECT,
            &tm_store::NewIssue {
                issue_type: Some("task".into()),
                title: Some("t".into()),
                fields: vec![("tier".into(), json!("gold"))],
                ..tm_store::NewIssue::default()
            },
        )
        .map(|(written, created)| {
            unpassed(written);
            created.issue
        })
        .unwrap();
    let refused = store
        .append_all(vec![
            draft(issue, set_field("tier", Value::Null)),
            draft(issue, set_field("status", json!("in_progress"))),
        ])
        .unwrap_err();
    assert!(
        (refused.to_string()).ends_with(" is missing fields it needs in in_progress: tier, area"),
        "{refused}"
    );
    assert_eq!(
        missing(refused),
        (
            vec!["tier".to_owned(), "area".to_owned()],
            Some("in_progress".to_owned())
        )
    );
    let alone = set(&mut store, issue, "tier", Value::Null).unwrap_err();
    assert_eq!(missing(alone), (vec!["tier".to_owned()], None));
}

#[test]
fn a_status_holds_an_issue_to_the_fields_it_requires() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(requiring());
    let issue = new_issue(&mut store);
    let refused = set(&mut store, issue, "status", json!("in_progress")).unwrap_err();
    assert_eq!(
        missing(refused),
        (vec!["area".to_owned()], Some("in_progress".to_owned()))
    );
    unpassed(
        store
            .append_all(vec![
                draft(issue, set_field("area", json!(3))),
                draft(issue, set_field("status", json!("in_progress"))),
            ])
            .unwrap(),
    );
    let cleared = set(&mut store, issue, "area", Value::Null).unwrap_err();
    assert_eq!(missing(cleared).0, ["area"]);
    let unprioritized = set(&mut store, issue, "status", json!("done")).unwrap_err();
    assert_eq!(
        missing(unprioritized),
        (vec!["priority".to_owned()], Some("done".to_owned()))
    );
    set(&mut store, issue, "priority", json!("high")).unwrap();
    set(&mut store, issue, "status", json!("done")).unwrap();

    let bug = store.create_issue(&jace(), PROJECT, "bug", "b").unwrap().0;
    set(&mut store, bug, "status", json!("in_progress")).unwrap();
}

#[test]
fn an_issue_short_in_one_status_may_not_enter_another_that_requires_the_same() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(requiring());
    let issue = new_issue(&mut store);
    imported(&mut store, issue, "status", json!("in_review"));
    assert_eq!(field(&store, issue, "status"), Some(json!("in_review")));
    set(&mut store, issue, "title", json!("still editable")).unwrap();
    let refused = set(&mut store, issue, "status", json!("in_progress")).unwrap_err();
    assert_eq!(missing(refused).1.as_deref(), Some("in_progress"));
    set(&mut store, issue, "status", json!("todo")).unwrap();
}

#[test]
fn an_undo_is_not_held_to_a_requirement_added_since() {
    let dir = TempDir::new();
    let clock = ManualClock::at(1_000);
    let mut store = open(&dir.db(), &clock);
    let issue = new_issue(&mut store);
    set(&mut store, issue, "status", json!("in_progress")).unwrap();
    let back = unpassed(
        store
            .append(draft(issue, set_field("status", json!("todo"))))
            .unwrap(),
    );
    drop(store);
    let mut store = open(&dir.db(), &clock).with_scheme(requiring());
    unpassed(store.undo(&jace(), back.op_id).unwrap().1);
    assert_eq!(field(&store, issue, "status"), Some(json!("in_progress")));
}

#[test]
fn a_new_issue_enters_its_starting_status() {
    let dir = TempDir::new();
    let mut starting = scheme();
    starting.workflows[0].statuses[1].requires = vec!["tier".into()];
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(starting);
    let refused = store
        .create_issue(&jace(), PROJECT, "task", "t")
        .unwrap_err();
    assert_eq!(
        missing(refused),
        (vec!["tier".to_owned()], Some("todo".to_owned()))
    );
}

/// A story's parent is an epic, and an epic takes none.
fn epics_hold_stories() -> tm_core::Scheme {
    let mut limited = scheme();
    for issue_type in &mut limited.types {
        issue_type.parents = match issue_type.id.as_str() {
            "story" => Parents::Listed(vec!["epic".into()]),
            "epic" => Parents::Listed(Vec::new()),
            _ => Parents::Any,
        };
    }
    limited
}

fn typed(store: &mut Store, issue_type: &str) -> Uuid {
    store
        .create_issue(&jace(), PROJECT, issue_type, issue_type)
        .unwrap()
        .0
}

fn parent_refusal(err: StoreError) -> (Uuid, Uuid, Vec<String>, String) {
    let message = err.to_string();
    let StoreError::ParentType(refusal) = err else {
        panic!("not a parent type refusal: {message}");
    };
    let child = refusal.child.expect("an Issue that exists");
    (child.id, refusal.parent.id, refusal.allowed, message)
}

#[test]
fn a_parent_its_type_does_not_allow_is_refused_either_way_round() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(epics_hold_stories());
    let [epic, user_story, task] = ["epic", "story", "task"].map(|t| typed(&mut store, t));
    let parent = |id: Uuid| json!(id.to_string());

    let (child, refused, allowed, message) =
        parent_refusal(set(&mut store, user_story, "parent", parent(task)).unwrap_err());
    assert_eq!(
        (child, refused, allowed),
        (user_story, task, vec!["epic".to_owned()])
    );
    assert_eq!(
        message,
        format!(
            "{} has type story, which takes a parent of type epic, so {} of type task cannot be its parent",
            key(&store, user_story),
            key(&store, task)
        )
    );
    let new = tm_store::NewIssue {
        issue_type: Some("story".into()),
        title: Some("s".into()),
        parent: Some(task),
        ..Default::default()
    };
    let err = store.create(&jace(), PROJECT, &new).unwrap_err();
    assert!(
        matches!(&err, StoreError::ParentType(refusal) if refusal.child.is_none()),
        "a create the refusal rolled back is named as new: {err}"
    );
    let fresh = Uuid::now_v7();
    let under_epic = tm_store::NewIssue {
        parent: Some(epic),
        ..new
    };
    let mut drafts: Vec<_> = under_epic
        .changes(store.schemes().here())
        .into_iter()
        .map(|change| draft(fresh, change))
        .collect();
    drafts.push(draft(epic, set_field("type", json!("task"))));
    let err = store.append_all(drafts).unwrap_err();
    assert!(
        matches!(&err, StoreError::ParentType(refusal) if refusal.child.is_none()),
        "named as new when its parent is retyped in the same batch: {err}"
    );
    set(&mut store, user_story, "parent", parent(epic)).unwrap();
    let (.., message) = parent_refusal(set(&mut store, epic, "parent", parent(task)).unwrap_err());
    assert!(message.contains("which takes no parent"), "{message}");

    let (child, refused, ..) =
        parent_refusal(set(&mut store, epic, "type", json!("task")).unwrap_err());
    assert_eq!((child, refused), (user_story, epic), "its child refuses it");
    set(&mut store, user_story, "type", json!("task")).unwrap();
    set(&mut store, user_story, "type", json!("story")).unwrap();
    set(&mut store, user_story, "parent", Value::Null).unwrap();

    let err = store
        .append_all(vec![
            draft(task, set_field("type", json!("story"))),
            draft(task, set_field("parent", parent(user_story))),
        ])
        .unwrap_err();
    assert_eq!(
        parent_refusal(err).1,
        user_story,
        "judged as the batch leaves it"
    );
    unpassed(
        store
            .append_all(vec![
                draft(user_story, set_field("parent", parent(task))),
                draft(task, set_field("type", json!("epic"))),
            ])
            .unwrap(),
    );
}

#[test]
fn a_parent_pair_the_scheme_now_refuses_stays_editable_undone_and_imported() {
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000));
    let [epic, user_story, task] = ["epic", "story", "task"].map(|t| typed(&mut store, t));
    set(&mut store, user_story, "parent", json!(task.to_string())).unwrap();
    assert_eq!(violations(&store, user_story), []);
    let mut store = store.with_scheme(epics_hold_stories());
    let under_task = [Violation::ParentType {
        issue_type: "story".into(),
        parent_type: "task".into(),
    }];
    assert_eq!(violations(&store, user_story), under_task);
    assert_eq!(violations(&store, task), [], "the child is the one listed");
    set(&mut store, user_story, "title", json!("kept")).unwrap();
    set(&mut store, task, "title", json!("kept")).unwrap();

    let moved = unpassed(
        store
            .append(draft(
                user_story,
                set_field("parent", json!(epic.to_string())),
            ))
            .unwrap(),
    );
    assert_eq!(violations(&store, user_story), []);
    unpassed(store.undo(&jace(), moved.op_id).unwrap().1);
    assert_eq!(
        field(&store, user_story, "parent"),
        Some(json!(task.to_string()))
    );
    assert_eq!(violations(&store, user_story), under_task);

    set(&mut store, user_story, "parent", json!(epic.to_string())).unwrap();
    let provenance = tm_store::Provenance {
        source: "beads:a".into(),
        at: tm_store::WallTime {
            utc_ms: 1,
            offset_min: 0,
        },
    };
    store
        .append_imported(vec![(
            draft(user_story, set_field("parent", json!(task.to_string()))),
            provenance,
        )])
        .unwrap();
    assert_eq!(
        field(&store, user_story, "parent"),
        Some(json!(task.to_string()))
    );
    assert_eq!(violations(&store, user_story), under_task);

    // A parent this store does not hold has no type to judge.
    store
        .connection()
        .execute(
            "UPDATE issues SET parent_id = ?1 WHERE id = ?2",
            [Uuid::now_v7().as_bytes(), user_story.as_bytes()],
        )
        .unwrap();
    assert_eq!(violations(&store, user_story), []);
}

fn violations(store: &Store, issue: Uuid) -> Vec<Violation> {
    store.issue(issue).unwrap().unwrap().violations
}

#[test]
fn a_version_url_and_file_paths_hold_only_their_shape_and_match_as_written() {
    let mut typed = scheme();
    for (name, field_type) in [
        ("release", FieldType::Version),
        ("docs", FieldType::Url),
        ("paths", FieldType::FilePaths),
    ] {
        typed
            .add_field(Field::custom(name, name, field_type, Vec::new()))
            .unwrap();
    }
    let dir = TempDir::new();
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_scheme(typed);
    let issue = new_issue(&mut store);

    set(&mut store, issue, "release", json!("1.2.0-rc.1")).unwrap();
    set(&mut store, issue, "docs", json!("https://example.com/a")).unwrap();
    for path in ["src/Main.rs", "docs/x.md"] {
        unpassed(store.append(draft(issue, add("paths", path))).unwrap());
    }
    for (name, value, reason) in [
        (
            "release",
            "v1.2",
            "is not a semantic version such as 1.2.0 or 2.0.0-rc.1",
        ),
        ("docs", "example.com", "is not an http or https URL"),
        ("paths", "src", "holds several values; add or remove them"),
    ] {
        let (_, refused, _) = refusal(set(&mut store, issue, name, json!(value)).unwrap_err());
        assert_eq!(refused, reason, "{name}");
    }
    let err = store
        .append(draft(issue, add("paths", "../outside")))
        .unwrap_err();
    assert_eq!(
        refusal(err).1,
        "is not a path relative to the repo root, written with / and no .."
    );

    let context = tm_core::filter::Context { me: None };
    for (filter, hits) in [
        ("release:1.2.0-rc.1", 1),
        ("release:1.2.0", 0),
        ("docs:https://example.com/a", 1),
        ("paths:src/Main.rs", 1),
        ("paths:src/main.rs", 0),
        ("paths:docs/x.md,nowhere.rs", 1),
    ] {
        assert_eq!(store.find(filter, context).unwrap().len(), hits, "{filter}");
    }
    unpassed(
        store
            .append(draft(issue, remove("paths", "src/Main.rs")))
            .unwrap(),
    );
    assert_eq!(
        store.find("paths:src/Main.rs", context).unwrap(),
        Vec::<Uuid>::new()
    );
}

#[test]
fn a_project_renamed_to_a_key_awaiting_its_scheme_takes_it_in_the_same_store() {
    let dir = TempDir::new();
    let mut kern = scheme();
    let mut team = Field::custom("team", "Team", FieldType::Text, Vec::new());
    team.required = true;
    kern.add_field(team).unwrap();
    let base = std::sync::Arc::new(scheme());
    let unheld = BTreeMap::from([("kern".to_owned(), kern.into())]);
    let schemes = tm_store::Schemes::new(base.clone(), base, BTreeMap::default(), unheld);
    let mut store = open(&dir.db(), &ManualClock::at(1_000)).with_schemes(schemes);
    store.create_issue(&jace(), PROJECT, "task", "t").unwrap();

    store
        .rename_project(&jace(), PROJECT, Some("KERN"), None)
        .unwrap();
    let err = store
        .create_issue(&jace(), PROJECT, "task", "t")
        .unwrap_err();
    let StoreError::MissingFields { fields, .. } = err else {
        panic!("{err}");
    };
    assert_eq!(fields, ["team"]);
}
