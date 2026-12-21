//! Violations: the ways an Issue breaks its Scheme. A write may not add one,
//! but a merge or a Scheme edit can leave one, so they are judged from an
//! Issue's state rather than from the write that reached it.

use serde::ser::{Serialize, SerializeMap, Serializer};

use crate::scheme::{Field, Scheme};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Violation {
    /// A field the Scheme requires holds no value.
    MissingField { field: String },
    /// A field the Issue's Status requires holds no value; naming the Status
    /// keeps it new when the Issue enters another that requires it too.
    MissingForStatus { status: String, field: String },
    /// The Issue holds a value for a field its type does not carry.
    UncarriedField { field: String },
    /// The Status is not one of its type's Workflow; an unknown type has none.
    StatusOutsideWorkflow,
}

/// `{"field", "rule", "status"}` with the keys it has, in the order a JSON
/// value sorts them, so a list written field by field matches one built as
/// a value.
impl Serialize for Violation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (rule, field, status) = match self {
            Self::MissingField { field } => ("missing_field", Some(field), None),
            Self::MissingForStatus { status, field } => {
                ("missing_for_status", Some(field), Some(status))
            }
            Self::UncarriedField { field } => ("uncarried_field", Some(field), None),
            Self::StatusOutsideWorkflow => ("status_outside_workflow", None, None),
        };
        let mut map = serializer.serialize_map(None)?;
        if let Some(field) = field {
            map.serialize_entry("field", field)?;
        }
        map.serialize_entry("rule", rule)?;
        if let Some(status) = status {
            map.serialize_entry("status", status)?;
        }
        map.end()
    }
}

/// The Violations of an Issue of `issue_type` in `status` under `scheme`:
/// missing fields, then those its Status requires, then uncarried ones, each
/// in the Scheme's order; `holds` says whether the Issue holds a value for a
/// field. An unset type or Status fits any Workflow.
#[must_use]
pub fn violations(
    scheme: &Scheme,
    (issue_type, status): (Option<&str>, Option<&str>),
    holds: impl Fn(&Field) -> bool,
) -> Vec<Violation> {
    let mut found: Vec<Violation> = scheme
        .fields
        .iter()
        .filter(|field| field.required && !holds(field))
        .map(|field| Violation::MissingField {
            field: field.name.clone(),
        })
        .collect();
    if let (Some(issue_type), Some(status)) = (issue_type, status) {
        found.extend(
            scheme
                .required_in(issue_type, status)
                .into_iter()
                .filter(|field| !field.required && !holds(field))
                .map(|field| Violation::MissingForStatus {
                    status: status.to_owned(),
                    field: field.name.clone(),
                }),
        );
    }
    if let Some(issue_type) = issue_type {
        found.extend(
            scheme
                .fields
                .iter()
                .filter(|field| !scheme.carries(issue_type, field) && holds(field))
                .map(|field| Violation::UncarriedField {
                    field: field.name.clone(),
                }),
        );
    }
    if let (Some(issue_type), Some(status)) = (issue_type, status)
        && scheme.category(issue_type, status).is_none()
    {
        found.push(Violation::StatusOutsideWorkflow);
    }
    found
}

/// The Violations `after` has that `before` did not: what a write may not add.
#[must_use]
pub fn added(before: &[Violation], after: Vec<Violation>) -> Vec<Violation> {
    after
        .into_iter()
        .filter(|violation| !before.contains(violation))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheme::FieldType;

    fn missing(name: &str) -> Violation {
        Violation::MissingField { field: name.into() }
    }

    #[test]
    fn an_issue_violates_its_required_fields_and_its_workflow() {
        let scheme = Scheme::built_in();
        let all = |_: &Field| true;
        assert_eq!(violations(&scheme, (Some("task"), Some("todo")), all), []);
        assert_eq!(violations(&scheme, (None, None), all), []);
        assert_eq!(
            violations(&scheme, (Some("task"), Some("gone")), all),
            [Violation::StatusOutsideWorkflow]
        );
        assert_eq!(
            violations(&scheme, (Some("gone"), Some("todo")), all),
            [Violation::StatusOutsideWorkflow]
        );
        let untitled = |field: &Field| field.name != "title" && field.name != "type";
        assert_eq!(
            violations(&scheme, (Some("task"), Some("gone")), untitled),
            [
                missing("type"),
                missing("title"),
                Violation::StatusOutsideWorkflow
            ]
        );
    }

    #[test]
    fn an_issue_violates_a_field_its_type_does_not_carry_only_while_holding_it() {
        let mut scheme = Scheme::built_in();
        for name in ["severity", "area"] {
            scheme
                .add_field(Field::custom(name, name, FieldType::Text, Vec::new()))
                .unwrap();
        }
        scheme.types[3].fields = Some(vec!["severity".into()]);
        let held = |field: &Field| !matches!(field.name.as_str(), "description" | "plan");
        assert_eq!(
            violations(&scheme, (Some("bug"), Some("todo")), held),
            [Violation::UncarriedField {
                field: "area".into()
            }]
        );
        assert_eq!(violations(&scheme, (Some("task"), Some("todo")), held), []);
        let without_area = |field: &Field| !matches!(field.name.as_str(), "area" | "plan");
        assert_eq!(
            violations(&scheme, (Some("bug"), Some("todo")), without_area),
            []
        );
        assert!(scheme.carries("bug", scheme.field("waiting_on").unwrap()));
        assert!(scheme.carries("bug", scheme.field("priority").unwrap()));
        assert!(scheme.carries("gone", scheme.field("area").unwrap()));
    }

    #[test]
    fn a_write_is_held_only_to_the_violations_it_adds() {
        let before = [missing("title"), Violation::StatusOutsideWorkflow];
        let after = vec![missing("title"), missing("status")];
        assert_eq!(added(&before, after), [missing("status")]);
    }
}
