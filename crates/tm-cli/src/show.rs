//! `tm show`: one Issue, its fields and its Claim.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use serde_json::{Value, json};
use tm_core::Scheme;
use tm_core::link::Readiness;
use tm_core::scheme::{Category, FieldType, PLAN, Status, WAITING_ON};
use tm_core::snooze::{self, Snooze};
use tm_store::{
    ClaimState, CommentRole, CommentView, Direction, IssueView, LinkView, Schemes, Store,
    StoreError,
};
use uuid::Uuid;

use crate::claim::{self, claim_json};
use crate::error::CliError;
use crate::fields;
use crate::follow;
use crate::here::{self, Here};
use crate::mention;
use crate::output::{Output, local_time, printable, short};

/// How many of an Issue's comments `show` prints, the latest kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Comments {
    Latest(usize),
    All,
}

impl Default for Comments {
    fn default() -> Self {
        Self::Latest(5)
    }
}

impl Comments {
    /// How many of `comments`, the oldest, are left out; never one of
    /// `kept`, such as the question the Issue waits on.
    fn earlier(self, comments: &[CommentView], kept: &[Uuid]) -> usize {
        let earlier = match self {
            Self::Latest(n) => comments.len().saturating_sub(n),
            Self::All => 0,
        };
        comments
            .iter()
            .position(|comment| kept.contains(&comment.id))
            .map_or(earlier, |first| earlier.min(first))
    }
}

pub(crate) fn comment_limit(value: &str) -> Result<Comments, String> {
    if value == "all" {
        return Ok(Comments::All);
    }
    value
        .parse()
        .map(Comments::Latest)
        .map_err(|_| format!("expected a whole number of comments or all, not {value:?}"))
}

#[derive(clap::Args)]
pub(crate) struct Show {
    /// The Issue's Key, such as CPL-42, or its full id.
    issue: String,
    /// Show the latest N comments, or all, as with no N; 5 unless given.
    #[arg(long, value_name = "N|all", num_args = 0..=1, default_missing_value = "all",
          value_parser = comment_limit)]
    comments: Option<Comments>,
    /// Also list this repository's branches named for it, and the commits
    /// with a `Closes` or `Refs` line for it.
    #[arg(long)]
    dev: bool,
}

/// The Issue may be named by an imported comment, such as `CMT-243`: its
/// Issue is shown, with that comment however old.
pub(crate) fn run(args: &Show) -> Result<Output, CliError> {
    let here = here::read()?;
    let shown = here.find(&args.issue).and_then(|(id, named)| {
        let limit = args.comments.unwrap_or_default();
        let mut output = render_with(&here.store, id, limit, named)?;
        if args.dev {
            let name = here.store.issue(id)?.map(|view| view.shown_key());
            crate::dev::add(&here, id, &name.unwrap_or_default(), &mut output)?;
        }
        Ok(output)
    });
    match shown {
        Ok(mut output) => {
            output.warnings.splice(0..0, here.warnings);
            Ok(output)
        }
        Err(err) => Err(err.warned(here.warnings)),
    }
}

/// An Issue as `show` prints it; `create` prints the Issue it made the same way.
pub(crate) fn render(here: &Here, id: Uuid) -> Result<Output, CliError> {
    render_with(&here.store, id, Comments::default(), None)
}

/// `id`'s Links, each with the Issue at its other end when it can be read.
fn linked(store: &Store, id: Uuid) -> Result<Vec<(LinkView, Option<IssueView>)>, CliError> {
    let links = store.links(id)?;
    let others: Vec<Uuid> = links.iter().map(|link| link.other).collect();
    let others: HashMap<Uuid, IssueView> = store
        .issues(&others)?
        .into_iter()
        .map(|other| (other.id, other))
        .collect();
    Ok(links
        .into_iter()
        .map(|link| {
            let other = others.get(&link.other).cloned();
            (link, other)
        })
        .collect())
}

/// `named` is a comment printed whatever `limit` leaves out.
pub(crate) fn render_with(
    store: &Store,
    id: Uuid,
    limit: Comments,
    named: Option<Uuid>,
) -> Result<Output, CliError> {
    let ((view, project, referred), (claim, now_ms), links, below) = store.read(|store| {
        let view = store.issue(id)?.ok_or_else(|| {
            CliError::new("not_found", format!("Issue {id} does not exist"))
                .with("kind", "issue")
                .with("id", id.to_string())
        })?;
        let project = store.project_key(view.project)?;
        let referred = referred(store, &view)?;
        let now_ms = store.utc_ms()?;
        let claim = store.claim_state_at(id, now_ms)?;
        let links = linked(store, id)?;
        let comments = shown_comments(store, &view, limit, named)?;
        let children = count_children(store.schemes(), &store.children(id)?);
        let membership = membership(store, &view)?;
        let (version, sessions) = (store.issue_version(id)?, store.sessions(id)?);
        let found = crate::finding::of_issue(store, id)?;
        let records = (store.checks(id)?, store.gates(id)?, found);
        let rest = (children, membership, version, sessions, records);
        let found = (view, project, referred);
        Ok::<_, CliError>((found, (claim, now_ms), links, (comments, rest)))
    })?;
    let ((comments, earlier), (children, membership, version, sessions, (checks, gates, found))) =
        below;
    let scheme = store.schemes().of(view.project);
    let moves = moves_to(scheme, &view);
    let mut fields = view.fields.clone();
    fields.remove("shortlist");
    fields.remove("shortlist_rank");
    let snoozed = view.snoozed(now_ms).is_some();
    let mut data = json!({
        "id": view.id,
        "key": view.key,
        "project": project,
        "category": view.category,
        "version": version,
        "fields": fields,
        "shortlist": membership.as_ref().map(Membership::json),
        "sets": view.sets,
        "parent": referred.get("parent"),
        "references": referred.iter().filter(|(field, _)| *field != "parent").collect::<BTreeMap<_, _>>(),
        "claim": claim.as_ref().and_then(ClaimState::held).map(|held| claim_json(held, now_ms)),
        "lapsed_claim": claim
            .as_ref()
            .and_then(ClaimState::lapsed)
            .map(|lapsed| claim_json(lapsed, now_ms)),
        "links": links.iter().map(|(link, other)| link_json(link, other.as_ref())).collect::<Vec<_>>(),
        "checks": checks,
        "gates": gates,
        "snoozed": snoozed,
        "comments": &comments_json(&comments)[earlier..],
        "earlier_comments": earlier,
        "children": children.json(),
        "moves_to": moves.iter().map(|status| status_json(status)).collect::<Vec<_>>(),
        "sessions": sessions.iter().map(crate::session::json).collect::<Vec<_>>(),
        "violations": view.violations,
    });

    let name = view.shown_key();
    let title = view
        .fields
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut text = format!("{name}  {}\n", printable(title));
    for (field, value) in fields.iter().filter(|(field, _)| *field != "title") {
        match (field.as_str(), value.as_str()) {
            (PLAN, Some(plan)) => write_plan(&mut text, &name, plan),
            (snooze::FIELD, Some(stored)) => {
                write_snooze(&mut text, stored, view.unended_snooze(now_ms).is_none());
            }
            _ => write_field(&mut text, scheme, field, value, referred.get(field)),
        }
        if field == "status" && !moves.is_empty() {
            let _ = writeln!(text, "moves to: {}", moves_line(&moves));
        }
    }
    let _ = writeln!(text, "version: {version}");
    crate::list::write_violations(&mut text, &view.violations);
    text.extend(membership.as_ref().map(Membership::line));
    for (field, members) in &view.sets {
        let shown: Vec<String> = members.values().map(|member| printable(member)).collect();
        let _ = writeln!(text, "{field}: {}", shown.join(", "));
    }
    write_claim(&mut text, claim.as_ref(), &view, now_ms);
    for (link, other) in &links {
        let _ = writeln!(text, "{}", link_line(link, other.as_ref()));
    }
    if let Some(line) = children.line() {
        let _ = writeln!(text, "{line}");
    }
    write_checks(&mut text, &checks);
    write_gates(&mut text, &gates);
    crate::finding::sections(store, &name, &found, (&mut data, &mut text))?;
    crate::session::write_section(&mut text, &sessions, now_ms);
    write_comments(&mut text, &name, &comments, earlier);
    let (text, mentions) = by_name(store, &view, &comments[earlier..], &text)?;
    data["mentions"] = mentions;
    Ok(Output::new(text, data))
}

/// `text` with each mention shown by name, and the mentions in the
/// description and `comments` as the JSON lists them.
fn by_name(
    store: &Store,
    view: &IssueView,
    comments: &[CommentView],
    text: &str,
) -> Result<(String, Value), CliError> {
    let names = mention::Names::of(store, [text])?;
    let description = view.fields.get("description").and_then(Value::as_str);
    let bodies = comments
        .iter()
        .filter(|comment| !comment.retracted)
        .map(|comment| comment.body.as_str());
    let listed = names.json(description.into_iter().chain(bodies));
    Ok((names.shown(text), listed))
}

/// An Issue's comments, and how many of the oldest `limit` leaves out,
/// keeping the `named` one and the question it waits on.
fn shown_comments(
    store: &Store,
    view: &IssueView,
    limit: Comments,
    named: Option<Uuid>,
) -> Result<(Vec<CommentView>, usize), StoreError> {
    let comments = store.comments(view.id)?;
    let waits_on = if view.fields.contains_key(WAITING_ON) {
        store.open_question(view.id)?.map(|question| question.id)
    } else {
        None
    };
    let kept: Vec<Uuid> = waits_on.into_iter().chain(named).collect();
    let earlier = limit.earlier(&comments, &kept);
    Ok((comments, earlier))
}

/// The id an import brought a comment with, such as Trekker's `CMT-243`.
pub(crate) fn imported_id(comment: &CommentView) -> Option<&str> {
    comment.import_id.as_deref()
}

/// A plan's length in place of its text, which `tm plan` prints.
fn write_plan(text: &mut String, name: &str, plan: &str) {
    let count = plan.lines().count();
    let noun = if count == 1 { "line" } else { "lines" };
    let _ = writeln!(text, "plan: {count} {noun} (tm plan {name})");
}

/// The snooze `stored`, which stays on the Issue once it has ended.
fn write_snooze(text: &mut String, stored: &str, ended: bool) {
    if let Some(snooze) = Snooze::parse(stored) {
        let verb = if ended { "ended, was " } else { "" };
        let _ = writeln!(text, "snooze: {verb}{}", crate::output::snooze_end(snooze));
    }
}

/// Each Check with its id's last digits, which `tm check` takes.
fn write_checks(text: &mut String, checks: &[tm_store::CheckView]) {
    if checks.is_empty() {
        return;
    }
    let done = checks.iter().filter(|check| check.done).count();
    let _ = writeln!(text, "Checks ({done} of {} done):", checks.len());
    for check in checks {
        let mark = if check.done { "x" } else { " " };
        let id = crate::output::short(check.id);
        let _ = writeln!(text, "  [{mark}] {}  ({id})", printable(&check.text));
    }
}

/// The timers; the question a human Gate waits on has its own line.
fn write_gates(text: &mut String, gates: &[tm_store::GateView]) {
    for gate in gates {
        if !matches!(gate.gate, tm_core::gate::Gate::Timer { .. }) {
            continue;
        }
        let verb = if gate.holds {
            "holds it back"
        } else {
            "held it back"
        };
        let _ = writeln!(
            text,
            "Gate: {verb} {}  ({})",
            crate::output::gate_wait(&gate.gate),
            crate::output::short(gate.id)
        );
    }
}

/// The comments after the first `earlier`, with a line counting those.
fn write_comments(text: &mut String, name: &str, comments: &[CommentView], earlier: usize) {
    if earlier > 0 {
        let noun = if earlier == 1 { "comment" } else { "comments" };
        let _ = writeln!(
            text,
            "\n{earlier} earlier {noun}: tm show {name} --comments all"
        );
    }
    for comment in &comments[earlier..] {
        write_comment(text, comment);
    }
}

/// Where a fallback stands, read from its own end of a Link of `on_failure`
/// readiness: `waiting` for its source to be cancelled, `not_needed` once
/// the source is done, `released` once it is cancelled.
fn fallback(link: &LinkView, other: Option<&IssueView>) -> Option<&'static str> {
    if link.readiness != Readiness::OnFailure || link.direction != Direction::Inward {
        return None;
    }
    Some(match other.and_then(|other| other.category) {
        Some(Category::Done) => "not_needed",
        Some(Category::Cancelled) => "released",
        _ => "waiting",
    })
}

fn link_json(link: &LinkView, other: Option<&IssueView>) -> Value {
    json!({
        "type": link.link_type,
        "direction": link.direction,
        "name": link.name,
        "readiness": link.readiness,
        "fallback": fallback(link, other),
        "other": {
            "id": link.other,
            "key": other.and_then(|other| other.key.clone()),
            "status": other.and_then(|other| other.fields.get("status")),
            "category": other.and_then(|other| other.category),
            "archived": other.map(follow::archived),
        },
    })
}

/// The Short-list an Issue is on, by name and place; its id and rank are
/// not shown (ADR 0016).
struct Membership {
    id: Uuid,
    name: Option<String>,
    position: usize,
    count: usize,
}

impl Membership {
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "position": self.position,
            "count": self.count,
        })
    }

    fn line(&self) -> String {
        let name = printable(self.name.as_deref().unwrap_or("(unnamed)"));
        let (position, count) = (self.position, self.count);
        format!("shortlist: {name} (position {position} of {count})\n")
    }
}

/// The list `view` is on and its place there.
fn membership(store: &Store, view: &IssueView) -> Result<Option<Membership>, CliError> {
    let Some(id) = view
        .fields
        .get("shortlist")
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(None);
    };
    let Some(list) = store.shortlist(id)?.filter(|list| !list.deleted) else {
        return Ok(None);
    };
    let members = store.shortlist_members(id)?;
    let Some(index) = members.iter().position(|member| *member == view.id) else {
        return Ok(None);
    };
    Ok(Some(Membership {
        id,
        name: list.name,
        position: index + 1,
        count: members.len(),
    }))
}

fn write_claim(text: &mut String, state: Option<&ClaimState>, view: &IssueView, now_ms: i64) {
    match state {
        None => {}
        Some(ClaimState::Held(claim)) if claim.handed => {
            let _ = writeln!(
                text,
                "handed to {} for {}, {}; its next session takes it with tm start (Claim {})",
                claim.agent,
                claim.on_behalf_of,
                claim::expiry(claim, now_ms),
                claim.id
            );
        }
        Some(ClaimState::Held(claim)) => {
            let _ = writeln!(
                text,
                "claimed by {}, {}{} (Claim {})",
                claim::holder(claim),
                claim::expiry(claim, now_ms),
                claim::covering(claim),
                claim.id
            );
        }
        Some(ClaimState::Lapsed(claim)) => {
            let takeable = if claim::takeable(view) {
                "; any Agent may take it"
            } else {
                ""
            };
            let _ = writeln!(
                text,
                "Claim by {} {} (Claim {}){takeable}",
                claim::holder(claim),
                claim::expiry(claim, now_ms),
                claim.id
            );
        }
    }
}

/// A Link by the other Issue's Key, marked when the ready queue no longer
/// counts the other Issue, so it does not read as open.
fn link_line(link: &LinkView, other: Option<&IssueView>) -> String {
    let name = tm_store::shown_key(other.and_then(|other| other.key.as_deref()), link.other);
    let mut marks = Vec::new();
    if let Some(status) = other
        .filter(|other| follow::finished(other))
        .and_then(|other| other.fields.get("status").and_then(Value::as_str))
    {
        marks.push(printable(status));
    }
    if other.is_some_and(follow::archived) {
        marks.push("archived".to_owned());
    }
    match fallback(link, other) {
        Some("waiting") => marks.push("this fallback waits until it is cancelled".to_owned()),
        Some("not_needed") => {
            marks.push("succeeded, so this fallback is no longer needed".to_owned());
        }
        Some("released") => marks.push("failed, so this fallback can start".to_owned()),
        _ => {}
    }
    if marks.is_empty() {
        format!("{} {name}", link.name)
    } else {
        format!("{} {name} ({})", link.name, marks.join(", "))
    }
}

/// One field: an Issue reference by Key, a time stored in milliseconds in
/// local time, and text of several lines indented under the field's name.
fn write_field(
    text: &mut String,
    scheme: &Scheme,
    field: &str,
    value: &Value,
    referred: Option<&Value>,
) {
    let instant = scheme
        .field(field)
        .filter(|def| def.field_type == FieldType::Datetime)
        .and(value.as_i64());
    let shown = match (referred, instant) {
        (Some(referred), _) => fields::referred_text(referred),
        (_, Some(utc_ms)) => local_time(utc_ms),
        _ => plain(value),
    };
    if shown.contains('\n') {
        let _ = writeln!(text, "{field}:");
        for line in shown.lines() {
            let _ = writeln!(text, "  {}", printable(line));
        }
    } else {
        let _ = writeln!(text, "{field}: {}", printable(&shown));
    }
}

/// The Statuses `view` can move to, as its Workflow allows; none when its
/// type has no Workflow.
fn moves_to<'a>(scheme: &'a Scheme, view: &IssueView) -> Vec<&'a Status> {
    let from = view.fields.get("status").and_then(Value::as_str);
    view.workflow(scheme)
        .map_or_else(Vec::new, |workflow| workflow.moves_from(from))
}

fn status_json(status: &Status) -> Value {
    json!({ "id": status.id, "label": status.label, "category": status.category })
}

/// Each Status by id, with its category where the id does not name it.
fn moves_line(moves: &[&Status]) -> String {
    moves
        .iter()
        .map(|status| {
            let category = status.category.id();
            if status.id == category {
                status.id.clone()
            } else {
                format!("{} ({category})", status.id)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A retracted comment keeps its place and author, not its words.
fn comment_json(comment: &CommentView) -> Value {
    let mut json = json!({
        "id": comment.id,
        "actor": comment.actor,
        "on_behalf_of": comment.on_behalf_of,
        "body": (!comment.retracted).then_some(&comment.body),
        "utc_ms": comment.utc_ms,
        "retracted": comment.retracted,
        "role": comment.role,
        "edited_utc_ms": comment.edited_ms,
        "source": comment.source,
    });
    if !comment.options.is_empty() && !comment.retracted {
        json["options"] = json!(comment.options);
    }
    json
}

/// Each comment as JSON; an answer that is one of its question's options
/// carries that option's number as `choice`.
fn comments_json(comments: &[CommentView]) -> Vec<Value> {
    let mut options: &[String] = &[];
    let mut all = Vec::with_capacity(comments.len());
    for comment in comments {
        let mut json = comment_json(comment);
        match comment.role {
            Some(CommentRole::Question) if !comment.retracted => options = &comment.options,
            Some(CommentRole::Answer) if !comment.retracted => {
                json["choice"] = json!(tm_core::op::choice(options, &comment.body));
            }
            _ => {}
        }
        all.push(json);
    }
    all
}

/// A question's options as numbered choices, `1. SQLite  2. Postgres`.
pub(crate) fn numbered(options: &[String]) -> String {
    options
        .iter()
        .enumerate()
        .map(|(i, option)| format!("{}. {}", i + 1, printable(option)))
        .collect::<Vec<_>>()
        .join("  ")
}

fn write_comment(text: &mut String, comment: &CommentView) {
    let by = match &comment.on_behalf_of {
        Some(human) => format!("{} for {human}", comment.actor),
        None => comment.actor.clone(),
    };
    let by = match comment.role {
        Some(CommentRole::Question) => format!("{by} asked"),
        Some(CommentRole::Answer) => format!("{by} answered"),
        Some(CommentRole::Withdrawn) => format!("{by} withdrew the question"),
        None => by,
    };
    let edited = if comment.edited_ms.is_some() {
        " (edited)"
    } else {
        ""
    };
    // The id is what `tm comment --edit` takes; an imported one goes by the
    // id its source gave it, which notes elsewhere cite.
    let id = imported_id(comment).map_or_else(|| short(comment.id), printable);
    let by = format!("{by}, {}{edited} [{id}]", local_time(comment.utc_ms));
    if comment.retracted {
        let _ = writeln!(text, "\n{by}: (retracted)");
        return;
    }
    let _ = writeln!(text, "\n{by}:");
    for line in comment.body.lines() {
        let _ = writeln!(text, "  {}", printable(line));
    }
    if !comment.options.is_empty() {
        let _ = writeln!(text, "  options: {}", numbered(&comment.options));
    }
}

/// An Issue's children by Status, and the archived ones counted apart, since
/// a list leaves them out.
struct Children {
    /// Finished work first and cancelled last, so progress reads left to right.
    by_status: Vec<(Option<String>, usize)>,
    archived: usize,
}

impl Children {
    fn json(&self) -> Value {
        let by_status: Vec<Value> = self
            .by_status
            .iter()
            .map(|(status, count)| json!({ "status": status, "count": count }))
            .collect();
        json!({ "by_status": by_status, "archived": self.archived })
    }

    /// Such as `Children: 12 done, 1 in_review, 5 todo (2 archived)`.
    fn line(&self) -> Option<String> {
        let counts: Vec<String> = self
            .by_status
            .iter()
            .map(|(status, count)| match status {
                Some(status) => format!("{count} {}", printable(status)),
                None => format!("{count} with no status"),
            })
            .collect();
        match (counts.is_empty(), self.archived) {
            (true, 0) => None,
            (true, archived) => Some(format!("Children: {archived} archived")),
            (false, 0) => Some(format!("Children: {}", counts.join(", "))),
            (false, archived) => Some(format!(
                "Children: {} ({archived} archived)",
                counts.join(", ")
            )),
        }
    }
}

/// Where a Status sorts: by category, then later in its Workflow first.
type Place = (u8, Reverse<usize>);

fn count_children(schemes: &Schemes, children: &[IssueView]) -> Children {
    let mut by_status: Vec<(Place, Option<String>, usize)> = Vec::new();
    let mut archived = 0;
    for child in children {
        if follow::archived(child) {
            archived += 1;
            continue;
        }
        let status = child.fields.get("status").and_then(Value::as_str);
        // A Status the Scheme does not define reads as Triage.
        let rank = match child.category {
            Some(Category::Done) => 0,
            Some(Category::Active) => 1,
            Some(Category::Todo) => 2,
            Some(Category::Triage) | None => 3,
            Some(Category::Cancelled) => 4,
        };
        let place = child
            .workflow(schemes.of(child.project))
            .and_then(|workflow| {
                workflow
                    .statuses
                    .iter()
                    .position(|s| Some(s.id.as_str()) == status)
            })
            .unwrap_or_default();
        let at = (rank, Reverse(place));
        // Children of other types can place one Status differently; the
        // earliest place wins, so the order does not follow the read order.
        let seen = by_status
            .iter_mut()
            .find(|(_, id, _)| id.as_deref() == status);
        match seen {
            Some((first, _, count)) => {
                *first = (*first).min(at);
                *count += 1;
            }
            None => by_status.push((at, status.map(str::to_owned), 1)),
        }
    }
    by_status.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Children {
        by_status: by_status
            .into_iter()
            .map(|(_, status, count)| (status, count))
            .collect(),
        archived,
    }
}

/// The Issues `view`'s reference fields name, `parent` included, by field.
fn referred(store: &Store, view: &IssueView) -> Result<BTreeMap<String, Value>, CliError> {
    let mut referred = BTreeMap::new();
    for (field, value) in &view.fields {
        if let Some(id) = value.as_str()
            && store.schemes().of(view.project).is_reference(field)
        {
            referred.insert(field.clone(), fields::referred(store, id)?);
        }
    }
    Ok(referred)
}

/// A value as a person reads it: strings without quotes.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tm_core::ProjectId;

    use super::*;

    fn child(issue_type: &str, status: Option<&str>, category: Option<Category>) -> IssueView {
        let mut fields = BTreeMap::from([("type".to_owned(), json!(issue_type))]);
        if let Some(status) = status {
            fields.insert("status".into(), json!(status));
        }
        IssueView {
            id: Uuid::now_v7(),
            key: None,
            project: ProjectId::from_uuid(Uuid::nil()),
            category,
            fields,
            sets: BTreeMap::new(),
            violations: Vec::new(),
            active_since_snooze: false,
            parent_type: None,
        }
    }

    #[test]
    fn an_issue_moves_to_its_workflows_other_statuses_or_none_without_a_workflow() {
        let scheme = Scheme::built_in();
        let ids = |view: &IssueView| -> Vec<String> {
            moves_to(&scheme, view)
                .iter()
                .map(|status| status.id.clone())
                .collect()
        };
        let done = child("task", Some("done"), Some(Category::Done));
        assert_eq!(
            ids(&done),
            ["triage", "todo", "in_progress", "in_review", "cancelled"]
        );
        assert_eq!(ids(&child("task", None, None)).len(), 6);
        let none: Vec<String> = Vec::new();
        assert_eq!(ids(&child("gone", Some("todo"), None)), none);
        let unknown = child("task", Some("blocked"), Some(Category::Triage));
        assert_eq!(
            ids(&unknown).len(),
            6,
            "a Status the Workflow lacks may move to any"
        );
        assert_eq!(
            moves_line(&moves_to(&scheme, &done)),
            "triage, todo, in_progress (active), in_review (active), cancelled"
        );
    }

    #[test]
    fn children_order_the_same_whatever_order_they_are_read_in() {
        let schemes = Schemes::one(Scheme::built_in());
        let mut children = vec![
            // An undefined type has no category.
            child("gone", Some("done"), None),
            child("task", Some("done"), Some(Category::Done)),
            child("task", Some("in_progress"), Some(Category::Active)),
            child("task", Some("blocked"), Some(Category::Triage)),
            child("task", Some("cancelled"), Some(Category::Cancelled)),
            child("task", None, None),
        ];
        let line = "Children: 2 done, 1 in_progress, 1 with no status, 1 blocked, 1 cancelled";
        let counted = count_children(&schemes, &children);
        assert_eq!(counted.line().as_deref(), Some(line));
        let unset = json!({ "status": null, "count": 1 });
        assert_eq!(counted.json()["by_status"][2], unset);
        children.reverse();
        let reversed = count_children(&schemes, &children);
        assert_eq!(reversed.line().as_deref(), Some(line));
    }
}
