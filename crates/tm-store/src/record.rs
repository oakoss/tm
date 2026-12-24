//! The `issue` record: an Issue's current state, as `tm export` writes it and
//! adapters write it for `tm import --records` (ADR 0013). Its JSON Schema is
//! `docs/specs/issue-record.schema.json`.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tm_core::Scheme;
use tm_core::finding::{Finding, State};
use tm_core::scheme::WAITING_ON;
use uuid::Uuid;

use crate::apply::uuid_from;
use crate::read::{self, IssueView};
use crate::{Schemes, StoreError};

/// The source a tm export gives its own Issues.
pub(crate) const TM_SOURCE: &str = "tm:";

/// One Issue. References to other Issues are another record's `source`, a
/// Key, or an Issue id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueRecord {
    /// `<system>:<id>`, such as `beads:tm-u8g.10`; a re-import finds the
    /// Issue by it.
    pub source: String,
    /// The key of the Project the Issue belongs to.
    pub project: String,
    /// The Issue's Key where it came from; shown, never assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Who created it; the import's runner when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter: Option<String>,
    /// Who last changed it; a re-import writes as them, else as its runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub archived: bool,
    /// When its snooze ends: RFC 3339, or `activity` while that still holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snooze: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Outward Links only, as each is filed under its source (ADR 0009).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkRecord>,
    /// Shown comments; a retracted one is not carried.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<CommentRecord>,
    /// Checks in the order they were added; a removed one is not carried.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckRecord>,
    /// Scheme fields by id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    /// The Short-list it is on (ADR 0016).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortlist: Option<MemberRecord>,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkRecord {
    #[serde(rename = "type")]
    pub link_type: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommentRecord {
    /// Stable at the source, so a re-import knows the comment again.
    pub id: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    pub body: String,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRecord {
    /// Stable at the source, so a re-import knows the Check again.
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub done: bool,
}

/// The list an Issue is on, named as its project line names it, and the
/// Issue's place there; never its rank, which has no meaning outside tm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberRecord {
    /// The list's source, such as `tm:<list id>`; an import matches by it
    /// first, then by name.
    pub source: String,
    /// Absent only for a list a merge brought without its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// From 1, in the list's order.
    pub position: u64,
}

/// A Short-list on a `project` line (ADR 0016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListRecord {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub actors: Vec<String>,
    pub size: u64,
}

/// A memory on a `project` line (ADR 0017).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryRecord {
    /// Such as `tm:<memory id>`; an import matches by it first, then by key.
    pub source: String,
    /// Absent only for a memory a merge brought without it, as a list's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// The live memories in `project`, ordered by id, as its project line names them.
pub(crate) fn memories(conn: &Connection, project: &str) -> Result<Vec<MemoryRecord>, StoreError> {
    let project = crate::apply::project_from(project)?;
    let mut memories = crate::memory::live(conn, project)?;
    memories.sort_by_key(|memory| memory.id);
    Ok(memories
        .into_iter()
        .map(|memory| MemoryRecord {
            source: list_source(memory.id),
            key: memory.key,
            body: memory.body,
        })
        .collect())
}

/// A Finding on a `project` line (ADR 0024). The Issues it names, under review
/// or carrying it, are by the id each `issue` line's `tm:` source gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportedFinding {
    /// `tm:<Finding id>`; an import matches by it first, then by sameness.
    pub source: String,
    pub finding: Finding,
    pub state: State,
    pub added_by: String,
    /// The human an Agent added it for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_for: Option<String>,
    /// RFC 3339.
    pub added: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_by: Option<String>,
    /// The human an Agent settled it for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_for: Option<String>,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<String>,
}

/// The live Findings in `project`, the oldest first, so an import adds them in
/// the order they are listed by.
pub(crate) fn findings(
    conn: &Connection,
    project: &str,
) -> Result<Vec<ExportedFinding>, StoreError> {
    let project = crate::apply::project_from(project)?;
    crate::finding::live(conn, project)?
        .into_iter()
        .rev()
        .map(|held| {
            Ok(ExportedFinding {
                source: tm_source(held.id),
                finding: held.finding,
                state: held.state,
                added_by: held.added_by,
                added_for: held.added_for,
                added: rfc3339(held.added_ms)?,
                settled_by: held.settled_by,
                settled_for: held.settled_for,
                settled: held.settled_ms.map(rfc3339).transpose()?,
            })
        })
        .collect()
}

/// The source a tm export gives Short-list `id`, as it gives an Issue.
#[must_use]
pub fn list_source(id: Uuid) -> String {
    format!("{TM_SOURCE}{id}")
}

/// The live lists in `project`, ordered by id, as its project line names them.
pub(crate) fn lists(conn: &Connection, project: &str) -> Result<Vec<ListRecord>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM shortlists WHERE project = ?1 AND deleted = 0 ORDER BY id",
    )?;
    let ids = stmt
        .query_map([project], |row| row.get::<_, Vec<u8>>(0))?
        .map(|id| uuid_from(&id?))
        .collect::<Result<Vec<_>, StoreError>>()?;
    let mut lists = Vec::with_capacity(ids.len());
    for id in ids {
        let list = crate::shortlist::read(conn, id)?.ok_or(StoreError::UnknownShortlist(id))?;
        lists.push(ListRecord {
            source: list_source(id),
            name: list.name,
            actors: list.actors,
            size: list.size,
        });
    }
    Ok(lists)
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// The source a tm export gives Issue `id`.
#[must_use]
pub fn tm_source(id: Uuid) -> String {
    format!("{TM_SOURCE}{id}")
}

/// An instant as RFC 3339 in UTC.
pub(crate) fn rfc3339(ms: i64) -> Result<String, StoreError> {
    jiff::Timestamp::from_millisecond(ms)
        .map(|at| at.to_string())
        .map_err(|err| StoreError::Corrupt(format!("time {ms} ms: {err}")))
}

/// Every Issue's record, ordered by id, read inside the caller's read
/// transaction.
pub(crate) fn issue_records(
    conn: &Connection,
    schemes: &Schemes,
) -> Result<Vec<IssueRecord>, StoreError> {
    let ids = {
        let mut stmt = conn.prepare("SELECT id FROM issues ORDER BY id")?;
        let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|row| uuid_from(&row?))
            .collect::<Result<Vec<_>, _>>()?
    };
    let keys = project_keys(conn)?;
    let held: BTreeSet<Uuid> = ids.iter().copied().collect();
    let mut places = places(conn)?;
    read::issues(conn, schemes, &ids)?
        .into_iter()
        .map(|view| {
            let place = places.remove(&view.id);
            let scheme = schemes.of_in(conn, view.project)?;
            issue_record(conn, scheme, &keys, &held, view, place)
        })
        .collect()
}

/// Each member of a list, by Issue, as its record names its place; the read
/// rule leaves a deleted list none.
fn places(conn: &Connection) -> Result<BTreeMap<Uuid, MemberRecord>, StoreError> {
    let mut stmt = conn.prepare("SELECT id FROM shortlists ORDER BY id")?;
    let lists = stmt
        .query_map([], |row| row.get::<_, Vec<u8>>(0))?
        .map(|id| uuid_from(&id?))
        .collect::<Result<Vec<_>, StoreError>>()?;
    let mut places = BTreeMap::new();
    for list in lists {
        let name = crate::shortlist::read(conn, list)?.and_then(|list| list.name);
        let members = crate::membership::ranked(conn, list)?;
        for (position, (issue, _)) in (1..).zip(members) {
            let place = MemberRecord {
                source: list_source(list),
                name: name.clone(),
                position,
            };
            places.insert(issue, place);
        }
    }
    Ok(places)
}

fn project_keys(conn: &Connection) -> Result<BTreeMap<String, String>, StoreError> {
    let mut stmt = conn.prepare("SELECT id, key FROM projects")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Each Issue reference among `fields` as its target's source, which an
/// import elsewhere resolves as it does `parent`. Only the id of an Issue
/// held here counts: other text, such as a value kept from before the field
/// became a reference, stays as it is, for the import to refuse.
fn as_sources(held: &BTreeSet<Uuid>, scheme: &Scheme, fields: &mut BTreeMap<String, Value>) {
    for (name, value) in fields {
        if let Some(text) = value.as_str()
            && scheme.is_reference(name)
            && let Ok(target) = Uuid::parse_str(text)
            && target.to_string() == text
            && held.contains(&target)
        {
            *value = Value::String(tm_source(target));
        }
    }
}

fn check_records(conn: &Connection, issue: Uuid) -> Result<Vec<CheckRecord>, StoreError> {
    Ok(read::checks(conn, issue)?
        .into_iter()
        .map(|check| CheckRecord {
            id: check.id.to_string(),
            text: check.text,
            done: check.done,
        })
        .collect())
}

fn issue_record(
    conn: &Connection,
    scheme: &Scheme,
    keys: &BTreeMap<String, String>,
    held: &BTreeSet<Uuid>,
    view: IssueView,
    shortlist: Option<MemberRecord>,
) -> Result<IssueRecord, StoreError> {
    let snooze = view.snooze_to_export().map(|snooze| snooze.to_string());
    let IssueView {
        id,
        key,
        project,
        mut fields,
        mut sets,
        ..
    } = view;
    let project = keys
        .get(&project.to_string())
        .cloned()
        .ok_or_else(|| StoreError::Corrupt(format!("Issue {id} has no Project {project}")))?;
    let mut text = |name: &str| match fields.remove(name) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    };
    let (issue_type, title, description, status, priority, assignee, reporter) = (
        text("type"),
        text("title"),
        text("description"),
        text("status"),
        text("priority"),
        text("assignee"),
        text("reporter"),
    );
    let parent = text("parent")
        .map(|parent| Uuid::parse_str(&parent).map(tm_source))
        .transpose()
        .map_err(|err| StoreError::Corrupt(format!("Issue {id}'s parent: {err}")))?;
    let time = |value: Option<Value>| value.and_then(|v| v.as_i64()).map(rfc3339).transpose();
    let created = time(fields.remove("created"))?;
    let updated = time(fields.remove("updated"))?;
    let archived = fields.remove("archived") == Some(Value::Bool(true));
    // Membership is `shortlist`, its place by position rather than rank.
    fields.remove("shortlist");
    fields.remove("shortlist_rank");
    fields.remove(tm_core::snooze::FIELD);
    // A record carries no question, so it carries no wait on one either.
    fields.remove(WAITING_ON);
    // What is left are the Scheme fields.
    as_sources(held, scheme, &mut fields);
    let labels = sets
        .remove("labels")
        .map_or_default(|set| set.into_values().collect());
    // A Scheme set field is carried as the list of its elements.
    for (name, set) in sets {
        fields.insert(name, Value::from(set.into_keys().collect::<Vec<_>>()));
    }
    let links = {
        let mut stmt =
            conn.prepare_cached("SELECT type, dst FROM links WHERE src = ?1 ORDER BY type, dst")?;
        let rows = stmt.query_map([id.as_bytes()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.map(|row| {
            let (link_type, dst) = row?;
            Ok(LinkRecord {
                link_type,
                target: tm_source(uuid_from(&dst)?),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?
    };
    let comments = read::comments(conn, id)?
        .into_iter()
        .filter(|comment| !comment.retracted)
        .map(|comment| {
            Ok(CommentRecord {
                id: comment.id.to_string(),
                actor: comment.actor,
                on_behalf_of: comment.on_behalf_of,
                body: comment.body,
                at: Some(rfc3339(comment.utc_ms)?),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let checks = check_records(conn, id)?;
    Ok(IssueRecord {
        source: tm_source(id),
        project,
        key,
        issue_type,
        title,
        description,
        status,
        priority,
        assignee,
        reporter,
        updated_by: None,
        labels,
        archived,
        snooze,
        parent,
        links,
        comments,
        checks,
        fields,
        shortlist,
        created,
        updated,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_a_held_issues_id_becomes_a_source() {
        let held = Uuid::now_v7();
        let id = held.to_string();
        let cases = [
            (json!(id), json!(tm_source(held))),
            (json!(Uuid::now_v7().to_string()), Value::Null),
            (json!(id.replace('-', "")), Value::Null),
            (json!(id.to_uppercase()), Value::Null),
            (json!("TM-1"), Value::Null),
        ];
        for (value, source) in cases {
            let mut fields = BTreeMap::from([
                ("parent".to_owned(), value.clone()),
                ("title".to_owned(), json!(id)),
            ]);
            as_sources(&BTreeSet::from([held]), &Scheme::built_in(), &mut fields);
            let kept = if source.is_null() {
                value.clone()
            } else {
                source
            };
            assert_eq!(fields["parent"], kept, "{value}");
            assert_eq!(fields["title"], json!(id), "not a reference field");
        }
    }

    const SCHEMA: &str = include_str!("../../../docs/specs/issue-record.schema.json");

    fn keys(value: &Value) -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    }

    fn names(value: &Value) -> BTreeSet<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect()
    }

    /// The published schema and the record type say the same thing: every
    /// field a full record writes, and only the required ones on a minimal.
    /// The full records are struct literals, so a new field must be set here.
    #[test]
    fn the_published_schema_matches_the_record() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        let text = |s: &str| Some(s.to_owned());
        let comment = CommentRecord {
            id: "1".into(),
            actor: "a".into(),
            on_behalf_of: text("b"),
            body: "c".into(),
            at: text("d"),
        };
        let link = LinkRecord {
            link_type: "blocks".into(),
            target: "x:2".into(),
        };
        let check = CheckRecord {
            id: "1".into(),
            text: "t".into(),
            done: true,
        };
        let full = IssueRecord {
            source: "x:1".into(),
            project: "CPL".into(),
            key: text("CPL-1"),
            issue_type: text("task"),
            title: text("t"),
            description: text("d"),
            status: text("todo"),
            priority: text("high"),
            assignee: text("a"),
            reporter: text("r"),
            updated_by: text("u"),
            labels: vec!["l".into()],
            archived: true,
            snooze: text("activity"),
            parent: text("x:0"),
            links: vec![link.clone()],
            comments: vec![comment.clone()],
            checks: vec![check.clone()],
            fields: BTreeMap::from([("f".to_owned(), json!(1))]),
            shortlist: Some(MemberRecord {
                source: "x:list".into(),
                name: text("docs"),
                position: 1,
            }),
            created: text("c"),
            updated: text("u"),
        };
        let member = serde_json::to_value(full.shortlist.clone()).unwrap();
        let member_schema = &schema["properties"]["shortlist"];
        assert_eq!(keys(&member), keys(&member_schema["properties"]));
        let unnamed: MemberRecord =
            serde_json::from_value(json!({"source": "x:list", "position": 1})).unwrap();
        let unnamed = serde_json::to_value(unnamed).unwrap();
        assert_eq!(names(&member_schema["required"]), keys(&unnamed));
        let (comment, link) = (
            serde_json::to_value(comment).unwrap(),
            serde_json::to_value(link).unwrap(),
        );
        let mut written = keys(&serde_json::to_value(&full).unwrap());
        written.insert("_type".into());
        assert_eq!(written, keys(&schema["properties"]));

        let minimal: IssueRecord =
            serde_json::from_value(json!({"source": "x:1", "project": "CPL"})).unwrap();
        let mut required = keys(&serde_json::to_value(&minimal).unwrap());
        required.insert("_type".into());
        assert_eq!(required, names(&schema["required"]));

        let items = |name: &str| schema["properties"][name]["items"].clone();
        assert_eq!(keys(&comment), keys(&items("comments")["properties"]));
        assert_eq!(keys(&link), keys(&items("links")["properties"]));
        assert_eq!(names(&items("links")["required"]), keys(&link));
        let bare: CommentRecord =
            serde_json::from_value(json!({"id": "1", "actor": "a", "body": "c"})).unwrap();
        assert_eq!(
            names(&items("comments")["required"]),
            keys(&serde_json::to_value(bare).unwrap())
        );
        let check = serde_json::to_value(check).unwrap();
        assert_eq!(keys(&check), keys(&items("checks")["properties"]));
        let open: CheckRecord = serde_json::from_value(json!({"id": "1", "text": "t"})).unwrap();
        assert_eq!(
            names(&items("checks")["required"]),
            keys(&serde_json::to_value(open).unwrap())
        );

        let levels: BTreeSet<String> = tm_core::scheme::PRIORITY_RANKS
            .iter()
            .map(|(level, _)| (*level).to_owned())
            .collect();
        assert_eq!(names(&schema["properties"]["priority"]["enum"]), levels);
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let err = serde_json::from_value::<IssueRecord>(
            json!({"source": "x:1", "project": "CPL", "asignee": "a"}),
        )
        .unwrap_err();
        assert!(err.to_string().contains("asignee"), "{err}");
    }
}
