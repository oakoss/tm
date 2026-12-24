//! Checks a [`Query`] against the Scheme and turns it into typed conditions.
//! Names and enumerated values match without case and come out in their
//! canonical spelling, so a store compares them exactly.

use uuid::Uuid;

use super::suggest::did_you_mean;
use super::{Direction, FilterError, OPEN, Query, Span, Term, Value, parse, same_field};
use crate::project::ProjectId;
use crate::scheme::{Category, Field, FieldType, PRIORITY_RANKS, Scheme};

/// Who is asking, for `@me`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Context<'a> {
    pub me: Option<&'a str>,
}

/// The Schemes whose Workflows place Issues in categories: each of `mapped`
/// for its Projects, `rest` for every other.
#[derive(Debug, Clone, Copy)]
pub struct Placing<'a> {
    pub mapped: &'a [(&'a [ProjectId], &'a Scheme)],
    pub rest: &'a Scheme,
}

impl<'a> Placing<'a> {
    fn each(self) -> impl Iterator<Item = (Option<&'a [ProjectId]>, &'a Scheme)> {
        self.mapped
            .iter()
            .map(|&(projects, scheme)| (Some(projects), scheme))
            .chain(std::iter::once((None, self.rest)))
    }
}

/// The (type, Status) pairs of one Scheme of a [`Placing`], by Project id;
/// `None` for the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryScope {
    pub projects: Option<Vec<String>>,
    pub pairs: Vec<(String, String)>,
    pub known: Vec<(String, String)>,
}

/// Where a condition reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A column on `issues`, NULL while unset.
    Column(&'static str),
    /// An integer column on `issues` that always holds a value.
    IntColumn(&'static str),
    /// A Scheme field's value row.
    SchemeValue(String),
    /// A set field's elements.
    Set(String),
    /// The Short-list an Issue is on, as ADR 0016's read rule gives it: a
    /// live list in the Issue's Project, with a rank.
    Shortlist,
    /// The Issues blocking this one, whatever their Status.
    Blockers,
    /// The Issues this one blocks, whatever their Status.
    Blocked,
    /// The Agent sessions whose operations wrote it.
    Sessions,
    /// The words of the Issue's title, description and comments not retracted.
    Text,
    /// The words of one field: `title`, `description` or a Scheme field.
    Words(String),
}

/// A filter field that takes an Issue by Key or id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueField {
    Parent,
    BlockedBy,
    Blocking,
}

impl IssueField {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Parent => "parent",
            Self::BlockedBy => "blocked_by",
            Self::Blocking => "blocking",
        }
    }

    fn target(self) -> Target {
        match self {
            Self::Parent => Target::Column("parent_id"),
            Self::BlockedBy => Target::Blockers,
            Self::Blocking => Target::Blocked,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Text(String),
    /// A person, compared without case: people are typed by hand.
    Name(String),
    Number(f64),
    Integer(i64),
    /// An Issue, compared by id.
    Issue(Uuid),
    /// A Short-list, compared by id.
    Shortlist(Uuid),
    /// A session's full id, or the end of one as `…6417eead` shortens it.
    Session(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    /// The target holds one of `values`; negated, it holds none of them,
    /// including when it holds nothing.
    Match {
        target: Target,
        values: Vec<Literal>,
        negated: bool,
    },
    Present {
        target: Target,
        present: bool,
    },
    /// The Issue's (type, Status) pair is one of its Project's scope's
    /// `pairs`. With `include_unknown`, a pair outside `known` also matches,
    /// since a Status the Scheme does not define reads as Triage.
    Category {
        scopes: Vec<CategoryScope>,
        include_unknown: bool,
        negated: bool,
    },
    /// `is:`: the Issue is in any of the states asked; negated, in none.
    /// `open` is what an open Issue meets, applied to both ends of a Link.
    Is {
        blocked: bool,
        blocking: bool,
        /// When asked, what an Issue must meet for a snooze to hold it back.
        snoozed: Option<Vec<Condition>>,
        open: Vec<Condition>,
        negated: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SortTarget {
    Column(&'static str),
    /// An integer rank whose 0 means unset, so it sorts last either way.
    Rank(&'static str),
    /// A person column, ordered without case as people are matched.
    Name(&'static str),
    /// A Scheme person field, ordered without case.
    SchemeName(String),
    SchemeNumber(String),
    SchemeText(String),
    /// A select field, ordered as the Scheme lists its options.
    SchemeOrder {
        field: String,
        order: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    pub target: SortTarget,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Resolved {
    /// All must hold.
    pub conditions: Vec<Condition>,
    pub sorts: Vec<Sort>,
    /// Archived Issues are left out unless the filter names `archived`.
    pub archived_named: bool,
}

/// How a field can be filtered and sorted.
enum Kind {
    /// A fixed list of values; each option is its id and what the store compares.
    Enumerated {
        target: Target,
        options: Vec<(String, Literal)>,
    },
    Person(Target),
    Boolean(Target),
    Number(String),
    Date(String),
    Select(String, Vec<String>),
    MultiSelect(String, Vec<String>),
    Labels,
    Category,
    /// `is:`, a [`Condition::Is`].
    Is,
    /// An Issue, named by id; a store turns Keys into ids before resolving.
    Issue(IssueField),
    /// A Scheme field holding an Issue's id, named the same way.
    Reference(Target),
    /// A Short-list, named by id; a store turns names into ids before
    /// resolving.
    Shortlist,
    /// A Project, named by id; a store turns Project keys into ids before
    /// resolving.
    Project,
    Session,
    /// Words or quoted phrases, matched word by word on their stems.
    Text,
    /// The same, in one field; `has:` and `no:` read the second target.
    Words(String, Target),
    /// A value matched as written.
    Exact(Target),
    /// Known, but filtering by value arrives later; `has:`/`no:` still work
    /// when there is a target.
    Later(&'static str, Option<Target>),
}

struct Filterable {
    name: String,
    kind: Kind,
    /// The sort target and whether it runs descending by default.
    sort: Option<(SortTarget, bool)>,
}

/// Every Status id the Scheme's workflows hold, each once, in workflow order.
fn status_ids(scheme: &Scheme) -> Vec<String> {
    let mut statuses: Vec<String> = Vec::new();
    for status in scheme
        .workflows
        .iter()
        .flat_map(|workflow| &workflow.statuses)
    {
        if !statuses.contains(&status.id) {
            statuses.push(status.id.clone());
        }
    }
    statuses
}

/// The names a filter term can start with whatever the Scheme adds.
#[must_use]
pub fn built_in_names() -> Vec<String> {
    let fields = filterable(&Scheme::built_in());
    let names = fields.into_iter().map(|field| field.name);
    names
        .chain(["sort", "no", "has"].map(str::to_owned))
        .collect()
}

/// Every field the filter language accepts. The error that lists valid fields
/// and the lookup both read this, so they cannot disagree.
fn filterable(scheme: &Scheme) -> Vec<Filterable> {
    let field = |name: &str, kind, sort| Filterable {
        name: name.to_owned(),
        kind,
        sort,
    };
    let text = |id: &str| (id.to_owned(), Literal::Text(id.to_owned()));
    let statuses = status_ids(scheme);
    let mut fields = vec![
        field(
            "type",
            Kind::Enumerated {
                target: Target::Column("type"),
                options: scheme.types.iter().map(|t| text(&t.id)).collect(),
            },
            Some((SortTarget::Column("type"), false)),
        ),
        field(
            "title",
            Kind::Words("title".into(), Target::Column("title")),
            Some((SortTarget::Column("title"), false)),
        ),
        field(
            "description",
            Kind::Words("description".into(), Target::Column("description")),
            None,
        ),
        field(
            "status",
            Kind::Enumerated {
                target: Target::Column("status"),
                options: statuses.iter().map(|id| text(id)).collect(),
            },
            Some((SortTarget::Column("status"), false)),
        ),
        field("category", Kind::Category, None),
        field(
            "priority",
            Kind::Enumerated {
                target: Target::IntColumn("priority"),
                options: PRIORITY_RANKS
                    .iter()
                    .map(|(id, rank)| ((*id).to_owned(), Literal::Integer(*rank)))
                    .collect(),
            },
            Some((SortTarget::Rank("priority"), true)),
        ),
        field(
            "assignee",
            Kind::Person(Target::Column("assignee")),
            Some((SortTarget::Name("assignee"), false)),
        ),
        field(
            "reporter",
            Kind::Person(Target::Column("reporter")),
            Some((SortTarget::Name("reporter"), false)),
        ),
        field("parent", Kind::Issue(IssueField::Parent), None),
        field("blocked_by", Kind::Issue(IssueField::BlockedBy), None),
        field("blocking", Kind::Issue(IssueField::Blocking), None),
        field("is", Kind::Is, None),
        field("shortlist", Kind::Shortlist, None),
        field("project", Kind::Project, None),
        field("key", Kind::Later("filtering by Key", None), None),
        field("agent", Kind::Later("filtering by Agent", None), None),
        field("claim", Kind::Later("filtering by Claim", None), None),
        field("session", Kind::Session, None),
        field("text", Kind::Text, None),
        field("labels", Kind::Labels, None),
        field(
            "archived",
            Kind::Boolean(Target::IntColumn("archived")),
            None,
        ),
        field(
            "created",
            Kind::Later("filtering by timestamp", None),
            Some((SortTarget::Column("created_ms"), true)),
        ),
        field(
            "updated",
            Kind::Later("filtering by timestamp", None),
            Some((SortTarget::Column("updated_ms"), true)),
        ),
    ];
    fields.extend(
        scheme
            .fields
            .iter()
            .filter(|def| !def.builtin)
            .map(scheme_field),
    );
    fields
}

fn scheme_field(def: &Field) -> Filterable {
    let name = def.name.clone();
    let options = || def.options.iter().map(|choice| choice.id.clone()).collect();
    let value = || Target::SchemeValue(name.clone());
    let (kind, sort) = match def.field_type {
        FieldType::Number => (
            Kind::Number(name.clone()),
            Some((SortTarget::SchemeNumber(name.clone()), false)),
        ),
        FieldType::Date => (
            Kind::Date(name.clone()),
            Some((SortTarget::SchemeText(name.clone()), true)),
        ),
        FieldType::SingleSelect => (
            Kind::Select(name.clone(), options()),
            Some((
                SortTarget::SchemeOrder {
                    field: name.clone(),
                    order: options(),
                },
                false,
            )),
        ),
        FieldType::MultiSelect => (Kind::MultiSelect(name.clone(), options()), None),
        FieldType::Boolean => (Kind::Boolean(value()), None),
        FieldType::Person => (
            Kind::Person(value()),
            Some((SortTarget::SchemeName(name.clone()), false)),
        ),
        FieldType::Datetime => (Kind::Later("filtering by timestamp", Some(value())), None),
        FieldType::Text | FieldType::RichText => (Kind::Words(name.clone(), value()), None),
        // Stored text would sort 1.10 before 1.9, so a version neither sorts
        // nor compares.
        FieldType::Version | FieldType::Url => (Kind::Exact(value()), None),
        FieldType::FilePaths => (Kind::Exact(Target::Set(name.clone())), None),
        FieldType::IssueReference => (Kind::Reference(value()), None),
        // `add_field` refuses these for Scheme fields.
        FieldType::Key
        | FieldType::Labels
        | FieldType::IssueType
        | FieldType::Status
        | FieldType::Priority
        | FieldType::Shortlist
        | FieldType::Rank
        | FieldType::Snooze => (Kind::Later("this field type", Some(value())), None),
    };
    Filterable { name, kind, sort }
}

/// Checks `query` against `scheme`. A `parent:` value must already be an
/// Issue's id: the caller looks Keys up, as `Store::find` does.
///
/// # Errors
///
/// [`FilterError::UnknownField`] or [`FilterError::UnknownValue`] with the
/// valid choices, [`FilterError::InvalidValue`] for a value of the wrong
/// type, [`FilterError::Unsupported`] for a field that cannot be filtered or
/// sorted that way yet, or [`FilterError::NoIdentity`] for `@me` with no one
/// to resolve it to.
pub fn resolve(
    query: &Query,
    scheme: &Scheme,
    context: Context<'_>,
) -> Result<Resolved, FilterError> {
    let placing = Placing {
        mapped: &[],
        rest: scheme,
    };
    resolve_placed(query, scheme, placing, context)
}

/// [`resolve`], with `category:`, `is:` and open work placing each Issue by
/// its own Project's Scheme in `placing`; names are still checked against
/// `scheme`.
///
/// # Errors
///
/// As [`resolve`].
pub fn resolve_placed(
    query: &Query,
    scheme: &Scheme,
    placing: Placing<'_>,
    context: Context<'_>,
) -> Result<Resolved, FilterError> {
    let fields = filterable(scheme);
    let mut resolved = Resolved::default();
    for term in &query.terms {
        let condition = match term {
            Term::Match {
                field,
                negated,
                values,
            } => {
                let def = lookup(&fields, field)?;
                resolved.archived_named |= def.name == "archived";
                match_condition(def, values, *negated, (scheme, placing), context)?
            }
            Term::Has { field, present } => {
                let def = lookup(&fields, field)?;
                resolved.archived_named |= def.name == "archived";
                Condition::Present {
                    target: present_target(def, field.1)?,
                    present: *present,
                }
            }
        };
        resolved.conditions.push(condition);
    }
    for key in &query.sorts {
        let def = lookup(&fields, &key.field)?;
        let (target, natural_desc) = def.sort.clone().ok_or_else(|| FilterError::Unsupported {
            construct: format!("sorting by {}", def.name),
            span: key.field.1,
        })?;
        let descending = key
            .direction
            .map_or(natural_desc, |direction| direction == Direction::Descending);
        resolved.sorts.push(Sort { target, descending });
    }
    Ok(resolved)
}

fn lookup<'a>(
    fields: &'a [Filterable],
    (name, span): &(String, Span),
) -> Result<&'a Filterable, FilterError> {
    fields
        .iter()
        .find(|def| same_field(&def.name, name))
        .ok_or_else(|| {
            let names = fields.iter().map(|def| def.name.as_str());
            FilterError::UnknownField {
                field: name.clone(),
                span: *span,
                valid: names.clone().map(str::to_owned).collect(),
                did_you_mean: did_you_mean(name, names),
            }
        })
}

fn present_target(def: &Filterable, span: Span) -> Result<Target, FilterError> {
    match &def.kind {
        // Priority's `none` is its unset value; archived always holds one.
        Kind::Boolean(Target::IntColumn(_))
        | Kind::Category
        | Kind::Project
        | Kind::Later(_, None) => Err(FilterError::Unsupported {
            construct: format!("has: and no: on {}, which always holds a value", def.name),
            span,
        }),
        Kind::Is => Err(FilterError::Syntax {
            message: "is is no field; write is:blocked or -is:blocked".into(),
            span,
        }),
        Kind::Text => Err(FilterError::Unsupported {
            construct: "has: and no: on text".into(),
            span,
        }),
        Kind::Enumerated { target, .. }
        | Kind::Person(target)
        | Kind::Boolean(target)
        | Kind::Words(_, target)
        | Kind::Exact(target)
        | Kind::Reference(target)
        | Kind::Later(_, Some(target)) => Ok(target.clone()),
        Kind::Issue(field) => Ok(field.target()),
        Kind::Number(field) | Kind::Date(field) | Kind::Select(field, _) => {
            Ok(Target::SchemeValue(field.clone()))
        }
        Kind::MultiSelect(field, _) => Ok(Target::Set(field.clone())),
        Kind::Labels => Ok(Target::Set("labels".into())),
        Kind::Shortlist => Ok(Target::Shortlist),
        Kind::Session => Ok(Target::Sessions),
    }
}

fn match_condition(
    def: &Filterable,
    values: &[(Value, Span)],
    negated: bool,
    (scheme, placing): (&Scheme, Placing<'_>),
    context: Context<'_>,
) -> Result<Condition, FilterError> {
    let target = match &def.kind {
        Kind::Enumerated { target, .. }
        | Kind::Person(target)
        | Kind::Boolean(target)
        | Kind::Exact(target)
        | Kind::Reference(target) => target.clone(),
        Kind::Issue(field) => field.target(),
        Kind::Number(field) | Kind::Date(field) | Kind::Select(field, _) => {
            Target::SchemeValue(field.clone())
        }
        Kind::MultiSelect(field, _) => Target::Set(field.clone()),
        Kind::Labels => Target::Set("labels".into()),
        Kind::Shortlist => Target::Shortlist,
        Kind::Project => Target::Column("project"),
        Kind::Session => Target::Sessions,
        Kind::Text => Target::Text,
        Kind::Words(field, _) => Target::Words(field.clone()),
        Kind::Category => return category(def, values, negated, placing),
        Kind::Is => return is(def, values, negated, (scheme, placing)),
        Kind::Later(construct, _) => {
            return Err(FilterError::Unsupported {
                construct: (*construct).to_owned(),
                span: values.first().map_or(Span(0, 0), |(_, span)| *span),
            });
        }
    };
    let values = values
        .iter()
        .map(|(value, span)| literal(def, value, *span, context))
        .collect::<Result<_, _>>()?;
    Ok(Condition::Match {
        target,
        values,
        negated,
    })
}

/// One value of a `field:value` term, as the store compares it.
fn literal(
    def: &Filterable,
    value: &Value,
    span: Span,
    context: Context<'_>,
) -> Result<Literal, FilterError> {
    let text = match (&def.kind, value) {
        (Kind::Person(_), Value::Me) => {
            return context
                .me
                .map(|me| Literal::Name(me.to_owned()))
                .ok_or(FilterError::NoIdentity { span });
        }
        (Kind::Issue(_) | Kind::Reference(_), Value::Me) => {
            return Err(invalid(def, "@me", span, "an Issue's Key or id"));
        }
        (Kind::Shortlist, Value::Me) => {
            return Err(invalid(def, "@me", span, SHORTLIST_VALUE));
        }
        (Kind::Project, Value::Me) => {
            return Err(invalid(def, "@me", span, PROJECT_VALUE));
        }
        (Kind::Session, Value::Me) => {
            return Err(invalid(def, "@me", span, SESSION_VALUE));
        }
        (_, Value::Me) => return Err(invalid(def, "@me", span, "a value, not a person")),
        (_, Value::Text(text)) if text.trim().is_empty() => {
            return Err(invalid(def, text, span, "a non-empty value"));
        }
        (_, Value::Text(text)) => text,
    };
    match &def.kind {
        Kind::Person(_) => Ok(Literal::Name(text.clone())),
        Kind::Enumerated { options, .. } => {
            let ids: Vec<String> = options.iter().map(|(id, _)| id.clone()).collect();
            let id = choose(def, text, span, &ids)?;
            Ok(options
                .iter()
                .find(|(option, _)| *option == id)
                .map_or(Literal::Text(id), |(_, literal)| literal.clone()))
        }
        Kind::Boolean(target) => {
            let flag = match text.to_ascii_lowercase().as_str() {
                "true" => 1,
                "false" => 0,
                _ => return Err(invalid(def, text, span, "true or false")),
            };
            Ok(match target {
                Target::IntColumn(_) => Literal::Integer(flag),
                _ => Literal::Number(f64::from(u8::from(flag == 1))),
            })
        }
        Kind::Number(_) => exact_number(text)
            .map(Literal::Number)
            .ok_or_else(|| invalid(def, text, span, "a number tm can store exactly")),
        Kind::Date(_) if is_date(text) => Ok(Literal::Text(text.clone())),
        Kind::Date(_) => Err(invalid(def, text, span, "a date written YYYY-MM-DD")),
        Kind::Select(_, ids) | Kind::MultiSelect(_, ids) => {
            Ok(Literal::Text(choose(def, text, span, ids)?))
        }
        Kind::Labels => Ok(Literal::Text(text.trim().to_lowercase())),
        Kind::Exact(_) => Ok(Literal::Text(text.clone())),
        Kind::Issue(_) => Uuid::parse_str(text.trim())
            .map(Literal::Issue)
            .map_err(|_| invalid(def, text, span, "an Issue's Key or id")),
        Kind::Reference(_) => Uuid::parse_str(text.trim())
            .map(|id| Literal::Text(id.to_string()))
            .map_err(|_| invalid(def, text, span, "an Issue's Key or id")),
        Kind::Shortlist => Uuid::parse_str(text.trim())
            .map(Literal::Shortlist)
            .map_err(|_| invalid(def, text, span, SHORTLIST_VALUE)),
        Kind::Project => text
            .trim()
            .parse::<ProjectId>()
            .map(|id| Literal::Text(id.to_string()))
            .map_err(|_| invalid(def, text, span, PROJECT_VALUE)),
        Kind::Session => {
            let text = text.trim();
            let id = text.strip_prefix('…').unwrap_or(text);
            if crate::actor::is_session_id(id) {
                Ok(Literal::Session(text.to_owned()))
            } else {
                Err(invalid(def, text, span, SESSION_VALUE))
            }
        }
        // The full-text index splits on everything but letters and digits,
        // so a value without one would match nothing.
        Kind::Text | Kind::Words(..) if text.chars().any(char::is_alphanumeric) => {
            Ok(Literal::Text(text.clone()))
        }
        Kind::Text | Kind::Words(..) => Err(invalid(def, text, span, "a word or a quoted phrase")),
        Kind::Category | Kind::Is | Kind::Later(..) => {
            Err(invalid(def, text, span, "a supported field"))
        }
    }
}

const SHORTLIST_VALUE: &str = "a Short-list's name or id";

const PROJECT_VALUE: &str = "a Project's key or id";

const SESSION_VALUE: &str = "a session's id, or its end as tm history shows it";

/// The id in `ids` that `text` names, ignoring case.
fn choose(def: &Filterable, text: &str, span: Span, ids: &[String]) -> Result<String, FilterError> {
    ids.iter()
        .find(|id| id.eq_ignore_ascii_case(text))
        .cloned()
        .ok_or_else(|| FilterError::UnknownValue {
            field: def.name.clone(),
            value: text.to_owned(),
            span,
            valid: ids.to_vec(),
            did_you_mean: did_you_mean(text, ids.iter().map(String::as_str)),
        })
}

fn invalid(def: &Filterable, value: &str, span: Span, expected: &str) -> FilterError {
    FilterError::InvalidValue {
        field: def.name.clone(),
        value: value.to_owned(),
        span,
        expected: expected.to_owned(),
    }
}

fn category(
    def: &Filterable,
    values: &[(Value, Span)],
    negated: bool,
    placing: Placing<'_>,
) -> Result<Condition, FilterError> {
    let ids: Vec<String> = Category::ALL.iter().map(|c| c.id().to_owned()).collect();
    let mut chosen = Vec::new();
    for (value, span) in values {
        let Value::Text(text) = value else {
            return Err(FilterError::InvalidValue {
                field: def.name.clone(),
                value: "@me".into(),
                span: *span,
                expected: "a Status category".into(),
            });
        };
        let category = Category::ALL
            .into_iter()
            .find(|category| category.id().eq_ignore_ascii_case(text))
            .ok_or_else(|| FilterError::UnknownValue {
                field: def.name.clone(),
                value: text.clone(),
                span: *span,
                valid: ids.clone(),
                did_you_mean: did_you_mean(text, ids.iter().map(String::as_str)),
            })?;
        chosen.push(category);
    }
    let scopes = placing
        .each()
        .map(|(projects, scheme)| {
            let mut pairs = Vec::new();
            let mut known = Vec::new();
            for issue_type in &scheme.types {
                let Some(workflow) = scheme.workflow(&issue_type.id) else {
                    continue;
                };
                for status in &workflow.statuses {
                    let pair = (issue_type.id.clone(), status.id.clone());
                    if chosen.contains(&status.category) {
                        pairs.push(pair.clone());
                    }
                    known.push(pair);
                }
            }
            CategoryScope {
                projects: projects
                    .map(|projects| projects.iter().map(ToString::to_string).collect()),
                pairs,
                known,
            }
        })
        .collect();
    Ok(Condition::Category {
        scopes,
        include_unknown: chosen.contains(&Category::Triage),
        negated,
    })
}

const SNOOZABLE: &str = "category:todo";

fn is(
    def: &Filterable,
    values: &[(Value, Span)],
    negated: bool,
    (scheme, placing): (&Scheme, Placing<'_>),
) -> Result<Condition, FilterError> {
    let ids = ["blocked", "blocking", "snoozed"].map(str::to_owned);
    let mut asked = ids.clone().map(|_| false);
    for (value, span) in values {
        let text = match value {
            Value::Text(text) => text,
            Value::Me => {
                return Err(invalid(def, "@me", *span, "blocked, blocking or snoozed"));
            }
        };
        let id = choose(def, text, *span, &ids)?;
        if let Some(at) = ids.iter().position(|known| *known == id) {
            asked[at] = true;
        }
    }
    // A value added to `ids` fails to compile here until it has a meaning.
    let [blocked, blocking, snoozed] = asked;
    let meets = |filter: &str| {
        let query = parse(filter)?;
        resolve_placed(&query, scheme, placing, Context::default())
            .map(|resolved| resolved.conditions)
    };
    Ok(Condition::Is {
        blocked,
        blocking,
        snoozed: snoozed.then(|| meets(SNOOZABLE)).transpose()?,
        open: meets(OPEN)?,
        negated,
    })
}

/// The [`IssueField`] `name` is, if any; a store turns its Keys into ids
/// before resolving.
#[must_use]
pub fn takes_issue(name: &str) -> Option<IssueField> {
    filterable(&Scheme::built_in())
        .into_iter()
        .find(|def| same_field(&def.name, name))
        .and_then(|def| match def.kind {
            Kind::Issue(field) => Some(field),
            _ => None,
        })
}

/// Whether `name` is a field of `scheme` that holds an Issue's id but is no
/// [`IssueField`]; a store turns its Keys into ids before resolving too.
#[must_use]
pub fn takes_reference(scheme: &Scheme, name: &str) -> bool {
    filterable(scheme)
        .into_iter()
        .any(|def| same_field(&def.name, name) && matches!(def.kind, Kind::Reference(_)))
}

/// A real calendar date in the one spelling the store keeps.
fn is_date(text: &str) -> bool {
    crate::scheme::is_date(text)
}

/// The largest integer an `f64` holds exactly; writes refuse anything larger.
const MAX_EXACT: f64 = 9_007_199_254_740_992.0;

/// A finite number within the range writes accept. It rounds to the nearest
/// `f64` exactly as a write of the same text would, so equal text matches.
fn exact_number(text: &str) -> Option<f64> {
    let integer = text.parse::<i128>().ok();
    let number = text.parse::<f64>().ok().filter(|n| n.is_finite())?;
    let in_range = match integer {
        Some(integer) => integer.unsigned_abs() <= 1 << 53,
        None => number.fract() != 0.0 || number.abs() < MAX_EXACT,
    };
    in_range.then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::parse;
    use crate::scheme::{Choice, SchemeError};

    fn scheme() -> Scheme {
        let mut scheme = Scheme::built_in();
        scheme
            .add_field(Field::custom(
                "tier",
                "Tier",
                FieldType::SingleSelect,
                vec![
                    Choice {
                        id: "gold".into(),
                        label: "Gold".into(),
                    },
                    Choice {
                        id: "free".into(),
                        label: "Free".into(),
                    },
                ],
            ))
            .unwrap();
        let tags = vec![Choice {
            id: "x".into(),
            label: "Ex".into(),
        }];
        for field in [
            Field::custom("area", "Area", FieldType::Number, Vec::new()),
            Field::custom("tags", "Tags", FieldType::MultiSelect, tags),
            Field::custom("flag", "Flag", FieldType::Boolean, Vec::new()),
            Field::custom("due", "Due", FieldType::Date, Vec::new()),
            Field::custom("owner", "Owner", FieldType::Person, Vec::new()),
        ] {
            scheme.add_field(field).unwrap();
        }
        scheme
    }

    fn run(filter: &str) -> Result<Resolved, FilterError> {
        resolve(
            &parse(filter).unwrap(),
            &scheme(),
            Context { me: Some("jace") },
        )
    }

    #[test]
    fn an_unknown_field_lists_every_valid_field() {
        let err = run("stauts:todo").unwrap_err();
        let FilterError::UnknownField {
            valid,
            did_you_mean,
            span,
            ..
        } = err
        else {
            panic!("{err:?}");
        };
        for field in ["status", "labels", "category", "priority", "tier", "area"] {
            assert!(
                valid.contains(&field.to_owned()),
                "{field} missing from {valid:?}"
            );
        }
        assert_eq!(did_you_mean.first().map(String::as_str), Some("status"));
        assert_eq!(span, Span(0, 6));
    }

    #[test]
    fn built_in_fields_without_a_filter_yet_say_so() {
        for filter in ["key:CPL-1", "agent:codex", "claim:x"] {
            let err = run(filter).unwrap_err();
            assert!(
                matches!(err, FilterError::Unsupported { .. }),
                "{filter}: {err:?}"
            );
        }
        for filter in ["has:archived", "no:created", "has:key", "has:category"] {
            let err = run(filter).unwrap_err();
            assert!(
                matches!(err, FilterError::Unsupported { .. }),
                "{filter}: {err:?}"
            );
        }
    }

    #[test]
    fn parent_takes_an_issue_id_and_refuses_anything_else() {
        let id = Uuid::from_u128(7);
        assert_eq!(
            run(&format!("-parent:{id}")).unwrap().conditions,
            [Condition::Match {
                target: Target::Column("parent_id"),
                values: vec![Literal::Issue(id)],
                negated: true,
            }]
        );
        for filter in ["parent:x", "parent:@me"] {
            let err = run(filter).unwrap_err();
            let FilterError::InvalidValue { expected, .. } = &err else {
                panic!("{filter}: {err:?}");
            };
            assert_eq!(expected, "an Issue's Key or id", "{filter}");
        }
    }

    #[test]
    fn blocked_by_and_blocking_take_issues_spelled_with_dash_or_underscore() {
        let id = Uuid::from_u128(7);
        for (filter, target) in [
            ("blocked-by", Target::Blockers),
            ("Blocked_By", Target::Blockers),
            ("blocking", Target::Blocked),
        ] {
            assert_eq!(
                run(&format!("{filter}:{id}")).unwrap().conditions,
                [Condition::Match {
                    target,
                    values: vec![Literal::Issue(id)],
                    negated: false,
                }],
                "{filter}"
            );
        }
        for (name, field) in [
            ("Parent", IssueField::Parent),
            ("blocked-by", IssueField::BlockedBy),
            ("BLOCKING", IssueField::Blocking),
        ] {
            assert_eq!(takes_issue(name), Some(field), "{name}");
        }
        assert_eq!(IssueField::BlockedBy.name(), "blocked_by");
        for name in ["shortlist", "is", "blocked"] {
            assert_eq!(takes_issue(name), None, "{name}");
        }
    }

    #[test]
    fn no_scheme_field_can_take_a_built_in_qualifiers_name() {
        let scheme = Scheme::built_in();
        for def in filterable(&scheme) {
            let field = Field::custom(&def.name, "X", FieldType::Text, Vec::new());
            let refused = match scheme.field(&def.name) {
                Some(existing) if !existing.builtin => SchemeError::DuplicateField,
                _ => SchemeError::ReservedField,
            };
            assert_eq!(
                Scheme::built_in().add_field(field),
                Err(refused(def.name.clone())),
                "{}",
                def.name
            );
        }
    }

    #[test]
    fn is_takes_states_read_against_the_open_issues() {
        let open = run(OPEN).unwrap().conditions;
        assert_eq!(
            run("-is:BLOCKED,blocking").unwrap().conditions,
            [Condition::Is {
                blocked: true,
                blocking: true,
                snoozed: None,
                open: open.clone(),
                negated: true,
            }]
        );
        assert_eq!(
            run("is:blocking").unwrap().conditions,
            [Condition::Is {
                blocked: false,
                blocking: true,
                snoozed: None,
                open: open.clone(),
                negated: false,
            }]
        );
        assert_eq!(
            run("is:snoozed").unwrap().conditions,
            [Condition::Is {
                blocked: false,
                blocking: false,
                snoozed: Some(run("category:todo").unwrap().conditions),
                open,
                negated: false,
            }]
        );
        let err = run("is:stuck").unwrap_err();
        let FilterError::UnknownValue { valid, .. } = &err else {
            panic!("{err:?}");
        };
        assert_eq!(valid, &["blocked", "blocking", "snoozed"]);
        for filter in ["has:is", "no:is"] {
            let err = run(filter).unwrap_err();
            assert!(
                matches!(err, FilterError::Syntax { .. }),
                "{filter}: {err:?}"
            );
        }
        let err = run("is:@me").unwrap_err();
        assert!(matches!(err, FilterError::InvalidValue { .. }), "{err:?}");
    }

    #[test]
    fn did_you_mean_ignores_case_and_offers_at_most_three() {
        let err = run("STAUTS:todo").unwrap_err();
        let FilterError::UnknownField { did_you_mean, .. } = err else {
            panic!("{err:?}");
        };
        assert_eq!(did_you_mean.first().map(String::as_str), Some("status"));
        let err = run("s:todo").unwrap_err();
        let FilterError::UnknownField { did_you_mean, .. } = err else {
            panic!("{err:?}");
        };
        assert!(did_you_mean.len() <= 3, "{did_you_mean:?}");
    }

    #[test]
    fn has_and_no_read_where_each_kind_is_stored() {
        let cases = [
            ("has:assignee", Target::Column("assignee")),
            ("has:priority", Target::IntColumn("priority")),
            ("has:tier", Target::SchemeValue("tier".into())),
            ("has:area", Target::SchemeValue("area".into())),
            ("has:labels", Target::Set("labels".into())),
            ("has:tags", Target::Set("tags".into())),
            ("has:title", Target::Column("title")),
            ("has:parent", Target::Column("parent_id")),
        ];
        for (filter, target) in cases {
            assert_eq!(
                run(filter).unwrap().conditions,
                [Condition::Present {
                    target,
                    present: true
                }],
                "{filter}"
            );
        }
    }

    #[test]
    fn enumerated_and_boolean_values_ignore_case() {
        let resolved = run("Type:BUG archived:FALSE flag:True").unwrap();
        assert_eq!(
            resolved.conditions,
            [
                Condition::Match {
                    target: Target::Column("type"),
                    values: vec![Literal::Text("bug".into())],
                    negated: false,
                },
                Condition::Match {
                    target: Target::IntColumn("archived"),
                    values: vec![Literal::Integer(0)],
                    negated: false,
                },
                Condition::Match {
                    target: Target::SchemeValue("flag".into()),
                    values: vec![Literal::Number(1.0)],
                    negated: false,
                },
            ]
        );
    }

    #[test]
    fn blank_and_unrepresentable_values_are_refused() {
        for filter in [
            r#"assignee:"""#,
            r#"labels:"  ""#,
            "area:NaN",
            "area:inf",
            "area:9007199254740993",
            "due:2026-02-31",
            "due:x",
        ] {
            let err = run(filter).unwrap_err();
            assert!(
                matches!(err, FilterError::InvalidValue { .. }),
                "{filter}: {err:?}"
            );
        }
    }

    #[test]
    fn value_errors_point_at_the_value() {
        let err = run("status:todo,reveiw").unwrap_err();
        let FilterError::UnknownValue { span, .. } = err else {
            panic!("{err:?}");
        };
        assert_eq!(span, Span(12, 18));
    }

    #[test]
    fn the_unknown_field_error_serializes_for_agents() {
        let err = run("stauts:todo").unwrap_err();
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["error"], "unknown_field");
        assert_eq!(json["span"], serde_json::json!([0, 6]));
        assert!(json["valid"].as_array().unwrap().contains(&"status".into()));
    }

    #[test]
    fn an_unknown_value_lists_the_options() {
        let err = run("status:reveiw").unwrap_err();
        let FilterError::UnknownValue {
            valid,
            did_you_mean,
            ..
        } = err
        else {
            panic!("{err:?}");
        };
        assert!(valid.contains(&"in_review".to_owned()));
        assert_eq!(did_you_mean, ["in_review"]);
    }

    #[test]
    fn names_and_enumerated_values_ignore_case() {
        let resolved = run("STATUS:In_Review Tier:GOLD labels:UI priority:High").unwrap();
        assert_eq!(
            resolved.conditions,
            [
                Condition::Match {
                    target: Target::Column("status"),
                    values: vec![Literal::Text("in_review".into())],
                    negated: false,
                },
                Condition::Match {
                    target: Target::SchemeValue("tier".into()),
                    values: vec![Literal::Text("gold".into())],
                    negated: false,
                },
                Condition::Match {
                    target: Target::Set("labels".into()),
                    values: vec![Literal::Text("ui".into())],
                    negated: false,
                },
                Condition::Match {
                    target: Target::IntColumn("priority"),
                    values: vec![Literal::Integer(3)],
                    negated: false,
                },
            ]
        );
    }

    #[test]
    fn at_me_is_the_human_asking() {
        let resolved = run("assignee:@me").unwrap();
        assert_eq!(
            resolved.conditions[0],
            Condition::Match {
                target: Target::Column("assignee"),
                values: vec![Literal::Name("jace".into())],
                negated: false,
            }
        );
        assert_eq!(
            run("owner:@ME").unwrap().conditions[0],
            Condition::Match {
                target: Target::SchemeValue("owner".into()),
                values: vec![Literal::Name("jace".into())],
                negated: false,
            }
        );
        let err = resolve(
            &parse("assignee:@me").unwrap(),
            &scheme(),
            Context::default(),
        )
        .unwrap_err();
        assert!(matches!(err, FilterError::NoIdentity { .. }), "{err:?}");
        let err = run("status:@me").unwrap_err();
        assert!(matches!(err, FilterError::InvalidValue { .. }), "{err:?}");
    }

    #[test]
    fn values_of_the_wrong_type_are_refused() {
        for filter in ["area:many", "archived:maybe"] {
            let err = run(filter).unwrap_err();
            assert!(
                matches!(err, FilterError::InvalidValue { .. }),
                "{filter}: {err:?}"
            );
        }
    }

    #[test]
    fn text_fields_search_their_own_words_and_timestamps_wait() {
        for (filter, field) in [("title:crash", "title"), ("description:x", "description")] {
            let resolved = run(filter).unwrap();
            assert_eq!(
                resolved.conditions[0],
                Condition::Match {
                    target: Target::Words(field.into()),
                    values: vec![Literal::Text(filter[field.len() + 1..].into())],
                    negated: false,
                },
                "{filter}"
            );
        }
        assert!(matches!(
            run("title:---").unwrap_err(),
            FilterError::InvalidValue { .. }
        ));
        assert!(matches!(
            run("created:2026-01-01").unwrap_err(),
            FilterError::Unsupported { .. }
        ));
        assert!(run("has:title no:description").is_ok());
    }

    #[test]
    fn a_category_covers_its_statuses_and_triage_covers_unknown_ones() {
        let resolved = run("category:active").unwrap();
        let Condition::Category {
            scopes,
            include_unknown,
            ..
        } = &resolved.conditions[0]
        else {
            panic!("{resolved:?}");
        };
        let [CategoryScope { pairs, .. }] = scopes.as_slice() else {
            panic!("{scopes:?}");
        };
        assert!(pairs.contains(&("bug".into(), "in_review".into())));
        assert!(!pairs.iter().any(|(_, status)| status == "todo"));
        assert!(!include_unknown);
        let resolved = run("category:Triage").unwrap();
        assert!(matches!(
            resolved.conditions[0],
            Condition::Category {
                include_unknown: true,
                ..
            }
        ));
    }

    #[test]
    fn sorts_take_natural_directions_unless_told() {
        let resolved = run("sort:priority,created,title,tier-desc").unwrap();
        let sorts: Vec<bool> = resolved.sorts.iter().map(|sort| sort.descending).collect();
        assert_eq!(sorts, [true, true, false, true]);
        assert!(matches!(
            &resolved.sorts[3].target,
            SortTarget::SchemeOrder { order, .. } if order == &["gold", "free"]
        ));
        let err = run("sort:labels").unwrap_err();
        assert!(matches!(err, FilterError::Unsupported { .. }), "{err:?}");
    }

    #[test]
    fn naming_archived_lifts_the_default() {
        assert!(!run("status:todo").unwrap().archived_named);
        assert!(run("archived:true").unwrap().archived_named);
        assert!(run("-archived:true").unwrap().archived_named);
    }

    #[test]
    fn dates_must_be_real_and_canonical() {
        assert!(is_date("2026-10-17"));
        assert!(is_date("2024-02-29"));
        for bad in [
            "2026-13-01",
            "2026-1-01",
            "17/10/2026",
            "2026-10-00",
            "2026-02-31",
            "2026-10-32",
            "20261017",
            "2026-10-17T00:00",
            "-000001-01-01",
            "+002026-10-17",
        ] {
            assert!(!is_date(bad), "{bad}");
        }
    }

    #[test]
    fn numbers_must_compare_exactly() {
        assert_eq!(exact_number("3"), Some(3.0));
        assert_eq!(exact_number("-2.5"), Some(-2.5));
        assert_eq!(exact_number("9007199254740992"), Some(MAX_EXACT));
        for bad in [
            "9007199254740993",
            "1e16",
            "9007199254740993e0",
            "NaN",
            "inf",
            "x",
        ] {
            assert_eq!(exact_number(bad), None, "{bad}");
        }
    }
}
