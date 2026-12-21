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
    /// [`Self::MissingForStatus`] for a field that holds only its type's
    /// Description template.
    UnfilledTemplate { status: String, field: String },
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
            Self::UnfilledTemplate { status, field } => {
                ("unfilled_template", Some(field), Some(status))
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

/// What an Issue holds for a field, as a requirement reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Value,
    /// Only its type's Description template, which meets no requirement; the
    /// store's `IssueView::held` gives it only for a description.
    Template,
    Nothing,
}

/// The Violations of an Issue of `issue_type` in `status` under `scheme`:
/// missing fields, then those its Status requires, then uncarried ones, each
/// in the Scheme's order; `held` says what the Issue holds for a field. An
/// unset type or Status fits any Workflow.
#[must_use]
pub fn violations(
    scheme: &Scheme,
    (issue_type, status): (Option<&str>, Option<&str>),
    held: impl Fn(&Field) -> Held,
) -> Vec<Violation> {
    let mut found: Vec<Violation> = scheme
        .fields
        .iter()
        .filter(|field| field.required && held(field) != Held::Value)
        .map(|field| Violation::MissingField {
            field: field.name.clone(),
        })
        .collect();
    if let (Some(issue_type), Some(status)) = (issue_type, status) {
        found.extend(
            scheme
                .required_in(issue_type, status)
                .into_iter()
                .filter(|field| !field.required)
                .filter_map(|field| {
                    let held = held(field);
                    let (status, field) = (status.to_owned(), field.name.clone());
                    match held {
                        Held::Value => None,
                        Held::Template => Some(Violation::UnfilledTemplate { status, field }),
                        Held::Nothing => Some(Violation::MissingForStatus { status, field }),
                    }
                }),
        );
    }
    if let Some(issue_type) = issue_type {
        found.extend(
            scheme
                .fields
                .iter()
                .filter(|field| !scheme.carries(issue_type, field) && held(field) != Held::Nothing)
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

impl Violation {
    /// The Status and field of a requirement it leaves unmet: an empty field
    /// and an unfilled template break the same one.
    #[must_use]
    pub fn unmet(&self) -> Option<(&str, &str)> {
        match self {
            Self::MissingForStatus { status, field } | Self::UnfilledTemplate { status, field } => {
                Some((status, field))
            }
            Self::MissingField { .. }
            | Self::UncarriedField { .. }
            | Self::StatusOutsideWorkflow => None,
        }
    }
}

/// Whether `before` had `violation`: writing a template into an empty field a
/// Status requires, or emptying it, breaks no requirement it did not.
#[must_use]
pub fn had(before: &[Violation], violation: &Violation) -> bool {
    before
        .iter()
        .any(|had| had == violation || (had.unmet().is_some() && had.unmet() == violation.unmet()))
}

/// The Violations `after` has that `before` did not: what a write may not add.
#[must_use]
pub fn added(before: &[Violation], after: Vec<Violation>) -> Vec<Violation> {
    after
        .into_iter()
        .filter(|violation| !had(before, violation))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheme::FieldType;

    fn missing(name: &str) -> Violation {
        Violation::MissingField { field: name.into() }
    }

    fn holding(held: bool) -> Held {
        if held { Held::Value } else { Held::Nothing }
    }

    #[test]
    fn an_issue_violates_its_required_fields_and_its_workflow() {
        let scheme = Scheme::built_in();
        let all = |_: &Field| Held::Value;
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
        let untitled = |field: &Field| holding(field.name != "title" && field.name != "type");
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
        let held = |field: &Field| holding(!matches!(field.name.as_str(), "description" | "plan"));
        assert_eq!(
            violations(&scheme, (Some("bug"), Some("todo")), held),
            [Violation::UncarriedField {
                field: "area".into()
            }]
        );
        assert_eq!(violations(&scheme, (Some("task"), Some("todo")), held), []);
        let without_area = |field: &Field| holding(!matches!(field.name.as_str(), "area" | "plan"));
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

    #[test]
    fn a_template_breaks_the_requirement_an_empty_field_does() {
        let mut scheme = Scheme::built_in();
        for workflow in &mut scheme.workflows {
            for status in &mut workflow.statuses {
                status.requires = vec!["description".into()];
            }
        }
        let judged = |description: Held| {
            violations(&scheme, (Some("task"), Some("in_progress")), |field| {
                if field.name == "description" {
                    description
                } else {
                    Held::Value
                }
            })
        };
        let unfilled = |status: &str| Violation::UnfilledTemplate {
            status: status.into(),
            field: "description".into(),
        };
        let empty = Violation::MissingForStatus {
            status: "in_progress".into(),
            field: "description".into(),
        };
        assert_eq!(judged(Held::Template), [unfilled("in_progress")]);
        assert_eq!(judged(Held::Nothing), std::slice::from_ref(&empty));
        assert_eq!(judged(Held::Value), []);
        let none: [Violation; 0] = [];
        let from_empty = std::slice::from_ref(&empty);
        assert_eq!(added(from_empty, vec![unfilled("in_progress")]), none);
        assert_eq!(added(&[unfilled("in_progress")], vec![empty.clone()]), none);
        assert_eq!(
            added(from_empty, vec![unfilled("done")]),
            [unfilled("done")]
        );
    }
}
