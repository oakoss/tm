//! `tm edit`: an Issue's fields, labels and parent, changed in one batch.

use std::collections::btree_map::Entry;
use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::scheme::FieldType;
use tm_core::{Actor, Change};
use tm_store::{Draft, IssueView, Store, WriteOptions};
use uuid::Uuid;

use crate::error::CliError;
use crate::fields::{self, quoted, set, split_pair, typed};
use crate::here::{self, Here};
use crate::mention;
use crate::output::{Output, printable};

#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("changes")
        .required(true)
        .multiple(true)
        .args(["set", "append", "unset", "labels", "remove_labels", "add", "remove", "parent", "no_parent"])
))]
pub(crate) struct Edit {
    /// The Issue's Key or full id.
    issue: String,
    /// Set a field, such as priority=high; FIELD=- reads the value from
    /// stdin. --priority high does the same. Repeat for more.
    #[arg(long, value_name = "FIELD=VALUE", value_parser = field_value)]
    set: Vec<(String, String)>,
    /// Add a paragraph to the end of a long text field, such as
    /// description=-, after a blank line.
    #[arg(long, value_name = "FIELD=VALUE", value_parser = field_value)]
    append: Vec<(String, String)>,
    /// Clear a field; repeat for more.
    #[arg(long, value_name = "FIELD", value_parser = unset_field)]
    unset: Vec<String>,
    /// Add a label; repeat for more.
    #[arg(long = "label", value_name = "LABEL")]
    labels: Vec<String>,
    /// Remove a label; repeat for more.
    #[arg(long = "remove-label", value_name = "LABEL")]
    remove_labels: Vec<String>,
    /// Add a value to a field that holds several, such as
    /// paths=src/main.rs; repeat for more.
    #[arg(long, value_name = "FIELD=VALUE", value_parser = fields::element_value)]
    add: Vec<(String, String)>,
    /// Remove a value from a field that holds several; repeat for more.
    #[arg(long, value_name = "FIELD=VALUE", value_parser = fields::element_value)]
    remove: Vec<(String, String)>,
    /// The new parent Issue's Key or id.
    #[arg(long, conflicts_with = "no_parent")]
    parent: Option<String>,
    /// Remove the parent.
    #[arg(long)]
    no_parent: bool,
    /// Write a field another Agent session's live Claim protects; only once
    /// that session has stopped work on it.
    #[arg(long)]
    force: bool,
    /// Refuse the write if a field it sets changed after this version, the
    /// one tm show printed when you read the Issue.
    #[arg(long, value_name = "VERSION")]
    if_version: Option<u64>,
}

impl Edit {
    /// `tm edit ISSUE --set FIELD=VALUE`, or `--unset FIELD` with no value,
    /// with `--if-version VERSION`, as `tm tui` makes it.
    pub(crate) fn field(
        issue: &str,
        field: &str,
        value: Option<&str>,
        if_version: Option<u64>,
    ) -> Self {
        let (set, unset) = match value {
            Some(value) => (vec![(field.to_owned(), value.to_owned())], Vec::new()),
            None => (Vec::new(), vec![field.to_owned()]),
        };
        Self {
            issue: issue.to_owned(),
            set,
            append: Vec::new(),
            unset,
            labels: Vec::new(),
            remove_labels: Vec::new(),
            add: Vec::new(),
            remove: Vec::new(),
            parent: None,
            no_parent: false,
            force: false,
            if_version,
        }
    }

    /// `tm edit ISSUE --no-parent`.
    pub(crate) fn unparenting(issue: &str) -> Self {
        let mut edit = Self::field(issue, "", None, None);
        edit.unset.clear();
        edit.no_parent = true;
        edit
    }

    /// `tm edit ISSUE` giving `field` the value `value` by the flag that
    /// takes it: `--label`, `--parent`, `--add` for a field of several
    /// values, else `--set`.
    pub(crate) fn giving(issue: &str, field: &str, value: &str, multi: bool) -> Self {
        let mut edit = Self::field(issue, field, Some(value), None);
        match field {
            "labels" => edit.labels = vec![value.to_owned()],
            "parent" => edit.parent = Some(value.to_owned()),
            _ if multi => edit.add = std::mem::take(&mut edit.set),
            _ => return edit,
        }
        edit.set.clear();
        edit
    }

    /// `tm edit ISSUE` giving each of `answers` by the flag its field takes,
    /// in one write; `multi` says which fields hold several values.
    pub(crate) fn answering(
        issue: &str,
        answers: &[(String, String)],
        multi: impl Fn(&str) -> bool,
    ) -> Self {
        let mut edit = Self::field(issue, "", None, None);
        edit.unset.clear();
        for (field, value) in answers {
            let one = Self::giving(issue, field, value, multi(field));
            edit.set.extend(one.set);
            edit.add.extend(one.add);
            edit.labels.extend(one.labels);
            edit.parent = one.parent.or(edit.parent);
        }
        edit
    }

    /// `tm edit ISSUE --remove FIELD=ELEM` for each of `elements`.
    pub(crate) fn removing(issue: &str, field: &str, elements: &[String]) -> Self {
        let mut edit = Self::field(issue, field, None, None);
        edit.unset.clear();
        edit.remove = elements
            .iter()
            .map(|elem| (field.to_owned(), elem.clone()))
            .collect();
        edit
    }
}

/// `--set FIELD=VALUE`. Labels and parent have their own flags; a Status is
/// refused when the command runs, with the move that changes it.
pub(crate) fn field_value(pair: &str) -> Result<(String, String), String> {
    let (field, value) = split_pair(pair)?;
    own_flag(&field).map(|()| (field, value))
}

/// `--unset FIELD`.
pub(crate) fn unset_field(field: &str) -> Result<String, String> {
    own_flag(field).map(|()| field.to_owned())
}

pub(crate) fn own_flag(field: &str) -> Result<(), String> {
    match field {
        "labels" => Err("change labels with --label and --remove-label".into()),
        "parent" => Err("change the parent with --parent or --no-parent".into()),
        _ => fields::not_owned(field),
    }
}

/// A field's value before and after the edit, as `--json` reports it.
pub(crate) struct Changed {
    pub(crate) field: String,
    pub(crate) before: Value,
    pub(crate) after: Value,
}

pub(crate) fn run(edit: &Edit) -> Result<Output, CliError> {
    here::write(|here| write(here, &edit.issue, edit))
}

/// Whether `refusal`, a `missing_fields`, gives `field` by `--add`: its fix
/// names each field by the flag `fields::placeholder` picks.
pub(crate) fn fix_adds(refusal: &CliError, field: &str) -> bool {
    let add = format!("--add {}", quoted(&format!("{field}=<value>")));
    refusal.fix.as_deref().is_some_and(|fix| fix.contains(&add))
}

/// Writes a person's answers to `refusal` as the one edit of `issue` its fix
/// names, at `place`, and shows it as it lands, warnings included.
pub(crate) fn give_answers(
    place: &here::Place,
    issue: &str,
    refusal: &CliError,
    answers: &[(String, String)],
) -> Result<(), CliError> {
    let edit = Edit::answering(issue, answers, |field| fix_adds(refusal, field));
    let output = here::write_at(place, |here| write(here, issue, &edit))?;
    crate::prompt::print_now(&output.text).map_err(|err| CliError::new("io", err))?;
    for warning in &output.warnings {
        eprintln!("tm: warning: {warning}");
    }
    Ok(())
}

/// Refuses, before piped text is read, the parent types the edit would leave
/// when it changes the type or gives a new `parent`.
fn check_parent_types(
    store: &Store,
    view: &IssueView,
    edit: &Edit,
    (parent, reparents): (Option<Uuid>, bool),
) -> Result<(), CliError> {
    let retype = edit
        .set
        .iter()
        .find(|(field, value)| {
            field == "type"
                && store.schemes().of(view.project).issue_type(value).is_some()
                && view.issue_type() != Some(value.as_str())
        })
        .map(|(_, value)| value.as_str());
    if retype.is_none() && !(reparents && parent.is_some()) {
        return Ok(());
    }
    store.check_parent_types(view.id, retype, parent)?;
    Ok(())
}

pub(crate) fn write(
    here: &mut Here,
    reference: &str,
    edit: &Edit,
) -> Result<(Output, Vec<String>), CliError> {
    let given: Vec<(String, String)> = edit.set.iter().chain(&edit.append).cloned().collect();
    fields::given_once(given.iter().map(|(field, _)| field).chain(&edit.unset))?;
    refuse_status(reference, edit)?;
    let id = here.issue(reference)?;
    let (view, read) = here.store.issue_with_version(id)?.ok_or_else(|| {
        CliError::new("not_found", format!("no Issue is {reference}"))
            .with("kind", "issue")
            .with("reference", reference)
    })?;
    let based_on = crate::moves::based_on(edit.if_version, read);
    let parent = match &edit.parent {
        Some(parent) => Some(here.issue(parent)?),
        None => None,
    };
    // Only a parent that changes is written, so only it is checked: a cycle a
    // merge left stays editable.
    let current = view.fields.get("parent").and_then(Value::as_str);
    let reparents = match parent {
        Some(parent) => current != Some(parent.to_string().as_str()),
        None => edit.no_parent && current.is_some(),
    };
    if let Some(parent) = parent.filter(|_| reparents) {
        here.store.check_parent(id, parent)?;
    }
    let parent = if reparents {
        parent
    } else {
        current.and_then(|current| Uuid::parse_str(current).ok())
    };
    check_parent_types(&here.store, &view, edit, (parent, reparents))?;
    let identity = here.writer()?;
    check_flags(&here.store, &view, edit)?;
    let options = WriteOptions {
        force: edit.force,
        based_on: Some(based_on),
        ..WriteOptions::default()
    };
    let forced = |err| CliError::past_claim(err, "tm edit --force");
    if !fields::piped(&given).is_empty() {
        check_before_reading(here, &view, edit, &identity.actor, (based_on, reparents))?;
    }
    // Read once all else is checked, so a mistake keeps the piped text.
    let blank = if fields::piped(&edit.append).is_empty() {
        "clear a field with --unset"
    } else {
        "give the text to add"
    };
    let scheme = here.store.schemes().of(view.project).clone();
    let mut values = fields::read_resolved(here, &scheme, &given, (blank, Some(&edit.issue)))?;
    for (field, value) in &mut values {
        if field == "description" {
            *value = mention::resolve(here, value)?;
        }
    }
    let appended = values.split_off(edit.set.len());
    let (changes, report) = changes(here, &view, edit, &values, &appended, parent)?;
    let mut warnings = identity.warnings.clone();
    warnings.extend(fields::entity_warnings(&changes));
    let name = view.shown_key();
    let data = |report: &[Changed]| {
        json!({
            "id": view.id,
            "key": view.key,
            "changed": report
                .iter()
                .map(|c| json!({ "field": c.field, "before": c.before, "after": c.after }))
                .collect::<Vec<_>>(),
        })
    };
    if changes.is_empty() {
        // Writing nothing loses nothing, but a version not read from the
        // Issue is still a mistake to report.
        here.store.check_version(id, based_on, &[])?;
        let mut output = Output::new(format!("{name}: nothing changed\n"), data(&[]));
        output.data["batch"] = Value::Null;
        return Ok((output, Vec::new()));
    }

    let drafts = changes
        .into_iter()
        .map(|change| Draft {
            actor: identity.actor.clone(),
            project: view.project,
            subject: id,
            change,
        })
        .collect();
    let written = here.store.write(drafts, &options).map_err(forced)?;
    let ops = here.passing(written);
    let mut text = String::new();
    for change in &report {
        let _ = writeln!(text, "{name}  {}", summary(change));
    }
    let output = here.undoable(
        mention::named(&here.store, Output::new(text, data(&report)))?,
        ops[0].op_id,
        &identity.actor,
    )?;
    Ok((output, warnings))
}

/// Refuses a write past a Claim or a changed version before piped text is
/// read, since a refusal after would lose it; the write checks again.
fn check_before_reading(
    here: &Here,
    view: &IssueView,
    edit: &Edit,
    actor: &Actor,
    (based_on, reparents): (i64, bool),
) -> Result<(), CliError> {
    let scheme = here.store.schemes().of(view.project);
    let set = fields::resolved(here, scheme, &edit.set, Some(&edit.issue))?;
    let mut written = fields::written(scheme, view, &set, &edit.unset);
    written.extend(edit.append.iter().map(|(field, _)| field.as_str()));
    if reparents {
        written.push("parent");
    }
    here.store
        .check_protected(actor, view.id, &written, edit.force)
        .map_err(|err| CliError::past_claim(err, "tm edit --force"))?;
    Ok(here.store.check_version(view.id, based_on, &written)?)
}

/// The Status changes only by `tm move`, which also releases a Claim when
/// work finishes (ADR 0009).
fn refuse_status(reference: &str, edit: &Edit) -> Result<(), CliError> {
    let target = edit
        .set
        .iter()
        .find(|(field, _)| field == "status")
        .map(|(_, value)| value.as_str())
        .or_else(|| {
            edit.unset
                .iter()
                .any(|field| field == "status")
                .then_some("STATUS")
        });
    match target {
        Some(target) => Err(CliError::new(
            "use_move",
            "the Status changes with tm move, which also releases a Claim when the work is done",
        )
        .fix(format!("tm move {} {}", quoted(reference), quoted(target)))),
        None => Ok(()),
    }
}

/// Refuses what the flags ask for that no value could make right: a field
/// the Scheme lacks or computes, one that cannot be cleared, a blank label
/// to add, or a label both added and removed.
fn check_flags(store: &Store, view: &IssueView, edit: &Edit) -> Result<(), CliError> {
    let scheme = store.schemes().of(view.project);
    fields::known(
        scheme,
        edit.set.iter().chain(&edit.append).map(|(field, _)| field),
    )?;
    for (name, value) in &edit.append {
        let long = scheme
            .field(name)
            .is_some_and(|field| field.field_type == FieldType::RichText);
        if !long {
            return Err(CliError::new(
                "invalid_value",
                format!("{name} takes no paragraphs; --append adds to a long text field, such as description"),
            )
            .with("field", name.as_str()));
        }
        if value.trim().is_empty() {
            return Err(
                CliError::new("invalid_value", format!("nothing to append to {name}"))
                    .with("field", name.as_str()),
            );
        }
    }
    fields::labels(&edit.labels)?;
    for name in &edit.unset {
        unsettable(store, view, name)?;
    }
    if let Some(both) = edit.labels.iter().find(|label| {
        edit.remove_labels
            .iter()
            .any(|removed| key(removed) == key(label))
    }) {
        return Err(CliError::new(
            "invalid_value",
            format!("{} is both added and removed", printable(both.trim())),
        )
        .with("field", "labels"));
    }
    fields::several(scheme, &edit.add, &edit.remove, |field, elem| {
        view.sets
            .get(field)
            .is_some_and(|held| held.contains_key(elem))
    })?;
    if let Some((field, both)) = edit.add.iter().find(|added| edit.remove.contains(added)) {
        return Err(CliError::new(
            "invalid_value",
            format!("{} is both added and removed", printable(both)),
        )
        .with("field", field.as_str()));
    }
    Ok(())
}

/// The `--add` and `--remove` changes the Issue does not already reflect, and
/// each field's elements before and after, as the store holds them.
fn elements(view: &IssueView, edit: &Edit, changes: &mut Vec<Change>, report: &mut Vec<Changed>) {
    let mut touched: Vec<&String> = Vec::new();
    for (field, _) in edit.add.iter().chain(&edit.remove) {
        if !touched.contains(&field) {
            touched.push(field);
        }
    }
    for field in touched {
        let before = view.sets.get(field).cloned().unwrap_or_default();
        let mut after = before.clone();
        for (_, elem) in edit.add.iter().filter(|(name, _)| name == field) {
            if let Entry::Vacant(entry) = after.entry(elem.clone()) {
                entry.insert(elem.clone());
                changes.push(fields::element(field, elem, true));
            }
        }
        for (_, elem) in edit.remove.iter().filter(|(name, _)| name == field) {
            if after.remove(elem).is_some() {
                changes.push(fields::element(field, elem, false));
            }
        }
        if after != before {
            report.push(Changed {
                field: field.clone(),
                before: json!(before.keys().collect::<Vec<_>>()),
                after: json!(after.keys().collect::<Vec<_>>()),
            });
        }
    }
}

/// A label keyed as the store keys labels: trimmed and lowercased.
fn key(label: &str) -> String {
    label.trim().to_lowercase()
}

/// The changes the flags ask for, leaving out any that would write a value
/// the Issue already has, and what each changes.
fn changes(
    here: &Here,
    view: &IssueView,
    edit: &Edit,
    values: &[(String, String)],
    appended: &[(String, String)],
    parent: Option<Uuid>,
) -> Result<(Vec<Change>, Vec<Changed>), CliError> {
    let scheme = here.store.schemes().of(view.project);
    let mut changes = Vec::new();
    let mut report = Vec::new();
    let mut field = |name: &str, after: Value, before: Option<&Value>| {
        let before = before.cloned().unwrap_or(Value::Null);
        if !same(&before, &after) {
            changes.push(set(name, after.clone()));
            report.push(Changed {
                field: name.to_owned(),
                before,
                after,
            });
        }
    };
    for (name, value) in values {
        field(name, typed(scheme, name, value), view.fields.get(name));
    }
    for (name, value) in appended {
        let before = view.fields.get(name);
        let after = match before.and_then(Value::as_str).map(str::trim_end) {
            Some(text) if !text.is_empty() => format!("{text}\n\n{value}"),
            _ => value.clone(),
        };
        field(name, json!(after), before);
    }
    for name in &edit.unset {
        field(name, Value::Null, view.fields.get(name));
    }

    let before = view.sets.get("labels").cloned().unwrap_or_default();
    let mut after = before.clone();
    for label in &edit.labels {
        if let Entry::Vacant(entry) = after.entry(key(label)) {
            entry.insert(label.trim().to_owned());
            changes.push(fields::label(label, true));
        }
    }
    for label in &edit.remove_labels {
        if after.remove(&key(label)).is_some() {
            changes.push(fields::label(label, false));
        }
    }
    if after != before {
        report.push(Changed {
            field: "labels".into(),
            before: json!(before.values().collect::<Vec<_>>()),
            after: json!(after.values().collect::<Vec<_>>()),
        });
    }
    elements(view, edit, &mut changes, &mut report);

    let current = view.fields.get("parent").and_then(Value::as_str);
    let wanted = match (parent, edit.no_parent) {
        (Some(parent), _) => Some(Some(parent.to_string())),
        (None, true) => Some(None),
        (None, false) => None,
    };
    if let Some(wanted) = wanted
        && wanted.as_deref() != current
    {
        let after = wanted.map_or(Value::Null, Value::String);
        changes.push(set("parent", after.clone()));
        report.push(Changed {
            field: "parent".into(),
            before: current.map_or(Value::Null, |id| json!(id)),
            after,
        });
    }
    for changed in &mut report {
        changed.before =
            fields::shown_value(&here.store, scheme, &changed.field, changed.before.take())?;
        changed.after =
            fields::shown_value(&here.store, scheme, &changed.field, changed.after.take())?;
    }
    Ok((changes, report))
}

/// Whether writing `after` over `before` would change nothing. A whole number
/// reads back as an integer, and `typed` gives a float.
pub(crate) fn same(before: &Value, after: &Value) -> bool {
    before == after || before.as_f64().is_some_and(|b| after.as_f64() == Some(b))
}

/// Whether `--unset` can clear `name`. Priority and archived always hold a
/// value, so clearing them would write their default; a field the Scheme
/// lacks clears only while the Issue still holds it.
fn unsettable(store: &Store, view: &IssueView, name: &str) -> Result<(), CliError> {
    if matches!(name, "priority" | "archived") {
        return Err(CliError::new(
            "invalid_value",
            format!("{name} always holds a value; set it instead, such as with --set {name}=..."),
        )
        .with("field", name));
    }
    let scheme = store.schemes().of(view.project);
    if let Some(def) = scheme.field(name) {
        if def.field_type.is_multi() {
            return Err(CliError::new(
                "invalid_value",
                format!("{name} holds several values; take them out with --remove"),
            )
            .with("field", name));
        }
        tm_store::settable(scheme, name)?;
        store.check_unset(view.id, name)?;
    } else if !view.fields.contains_key(name) {
        tm_store::settable(scheme, name)?;
    }
    Ok(())
}

/// A value as a change line shows it; an Issue reference by Key.
pub(crate) fn shown(value: &Value) -> String {
    match value {
        Value::Null => "(none)".to_owned(),
        Value::Array(items) if items.is_empty() => "(none)".to_owned(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map_or_else(|| item.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(_) => fields::referred_text(value),
        other => other.to_string(),
    }
}

/// Whether a shown value is too long for one change line.
pub(crate) fn long(text: &str) -> bool {
    text.contains('\n') || text.chars().count() > 60
}

/// One line for a change: old to new, or for text of several lines or more
/// than a line's length, how many lines it went from and to.
pub(crate) fn summary(change: &Changed) -> String {
    let (before, after) = (shown(&change.before), shown(&change.after));
    if long(&before) || long(&after) {
        let lines = |value: &Value, text: &str| {
            if value.is_null() {
                0
            } else {
                text.lines().count()
            }
        };
        printable(&format!(
            "{}: changed ({} → {} lines)",
            change.field,
            lines(&change.before, &before),
            lines(&change.after, &after)
        ))
    } else {
        printable(&format!("{}: {before} → {after}", change.field))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_given_by_the_one_flag_its_field_takes() {
        let given = |field, multi| {
            let edit = Edit::giving("TM-1", field, "v", multi);
            let filled = [
                ("set", !edit.set.is_empty()),
                ("label", !edit.labels.is_empty()),
                ("parent", edit.parent.is_some()),
                ("add", !edit.add.is_empty()),
            ];
            let filled: Vec<&str> = (filled.iter())
                .filter(|(_, filled)| *filled)
                .map(|(flag, _)| *flag)
                .collect();
            filled
        };
        assert_eq!(given("area", false), ["set"]);
        assert_eq!(given("labels", true), ["label"]);
        assert_eq!(given("parent", false), ["parent"]);
        assert_eq!(given("paths", true), ["add"]);
        let removing = Edit::removing("TM-1", "paths", &["a".into(), "b".into()]);
        assert!(removing.unset.is_empty() && removing.set.is_empty());
        assert_eq!(removing.remove.len(), 2);
    }

    #[test]
    fn a_number_is_the_same_whether_read_as_an_integer_or_a_float() {
        assert!(same(&json!(3), &json!(3.0)));
        assert!(!same(&json!(3), &json!(3.5)));
        assert!(!same(&json!("3"), &json!(3.0)));
        assert!(same(&Value::Null, &Value::Null));
    }
}
