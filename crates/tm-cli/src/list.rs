//! `tm list`: the Issues a filter matches.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;

use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use tm_core::ProjectId;
use tm_core::filter::{Context, FilterError, open_unless_named};
use tm_core::gate::Gate;
use tm_core::scheme::{Category, FieldType};
use tm_core::violation::Violation;
use tm_store::{IssueView, Store, StoreError};
use uuid::Uuid;

use crate::error::CliError;
use crate::here::{self, Here};
use crate::identity;
use crate::output::{Output, gate_wait, printable, snooze_end};

#[derive(clap::Args)]
pub(crate) struct List {
    /// A filter such as `status:todo priority:high -labels:bug`,
    /// `is:blocked`, `no:parent`, or words to search for (`login timeout`);
    /// a Key, or an id from before an import, finds its Issue.
    pub(crate) filter: Vec<String>,
    /// Show at most this many.
    #[arg(long)]
    pub(crate) limit: Option<usize>,
    /// Every Status, done and cancelled included, rather than only the
    /// open work.
    #[arg(long)]
    pub(crate) all: bool,
    /// Only the Issues that touch this file, or one under this directory,
    /// by a file-path field or their Claim's paths, and the Findings on
    /// it, the settled ones too with --all.
    #[arg(long)]
    pub(crate) path: Option<String>,
    /// List again each time another process writes or a held Claim
    /// lapses, until interrupted.
    #[arg(long)]
    pub(crate) watch: bool,
}

pub(crate) fn run(asked: &List, json: bool) -> Result<Output, CliError> {
    let here = here::read()?;
    match list(&here, asked, json) {
        Ok(mut output) => {
            let own = std::mem::replace(&mut output.warnings, here.warnings);
            output.warnings.extend(own);
            Ok(output)
        }
        Err(err) => Err(err.warned(here.warnings)),
    }
}

/// Of `ids`, the Issues in `projects` that touch `path`, a directory when
/// `dir`: a file-path field or a live Claim of theirs names it, or something
/// under it. Another repo's Issues name paths from a root of their own.
fn touching(
    store: &Store,
    (ids, projects): (&[Uuid], &[ProjectId]),
    (path, dir): (&str, bool),
) -> Result<Vec<Uuid>, CliError> {
    let covered = |pattern: &str| {
        // One gone from disk is still known by the names under it.
        tm_core::paths::covers(pattern, path)
            || crate::finding::within(pattern, path)
            || (dir && tm_core::paths::reaches(pattern, path))
    };
    let claims = store.claims()?.held;
    let claimed: HashSet<Uuid> = (claims.iter())
        .filter(|claim| claim.paths.iter().any(|pattern| covered(pattern)))
        .map(|claim| claim.issue)
        .collect();
    let named = |view: &IssueView| {
        let scheme = store.schemes().of(view.project);
        view.sets.iter().any(|(field, elems)| {
            let paths = (scheme.field(field)).is_some_and(|f| f.field_type == FieldType::FilePaths);
            paths && elems.keys().any(|elem| covered(elem))
        })
    };
    Ok((store.issues(ids)?.iter())
        .filter(|view| projects.contains(&view.project))
        .filter(|view| claimed.contains(&view.id) || named(view))
        .map(|view| view.id)
        .collect())
}

fn list(here: &Here, asked: &List, json: bool) -> Result<Output, CliError> {
    let mut output = listed(here, asked, json)?;
    if asked.path.is_some() {
        output.warnings.extend(crate::finding::unmapped(here)?);
    }
    Ok(output)
}

/// The Issues the filter matches. A filter of one word that names an Issue by
/// Key or import id gives that one first, whatever its Status.
fn matching(here: &Here, asked: &List) -> Result<Vec<Uuid>, CliError> {
    let filter = asked.filter.join(" ");
    let word = filter.trim();
    let quoted = (word.strip_prefix('"')).and_then(|rest| rest.strip_suffix('"'));
    let mut ids = here.store.issues_named(quoted.unwrap_or(word))?;
    match find(here, &open_unless_named(&filter, asked.all)) {
        // A term that is also some Issue's whole source stays a term.
        Ok(found) if quoted.is_none() && word.contains(':') => Ok(found),
        Ok(found) => {
            let named = ids.len();
            for id in found {
                if !ids[..named].contains(&id) {
                    ids.push(id);
                }
            }
            Ok(ids)
        }
        // A whole source such as `beads:ui-9re.5` is no term.
        Err(err) if err.code == "unknown_field" && !ids.is_empty() => Ok(ids),
        Err(err) => Err(err),
    }
}

fn listed(here: &Here, asked: &List, json: bool) -> Result<Output, CliError> {
    let (limit, all) = (asked.limit, asked.all);
    let path = asked
        .path
        .as_deref()
        .map(crate::finding::path_given)
        .transpose()?;
    let findings = match &path {
        Some(path) => Some(crate::finding::on_path(here, path, all)?),
        None => None,
    };
    let now_ms = here.store.utc_ms()?;
    let (total, views, projects, (blockers, gates)) = here.store.read(|store| {
        let mut ids = matching(here, asked)?;
        if let Some(path) = &path {
            let root = tm_store::workspace::repo_root(&here.found.dir)?;
            let root = root.as_deref().unwrap_or(&here.found.dir);
            let projects = crate::finding::mapped(here)?;
            ids = touching(store, (&ids, &projects), (path, root.join(path).is_dir()))?;
        }
        let shown = &ids[..limit.map_or(ids.len(), |limit| limit.min(ids.len()))];
        let views = store.issues(shown)?;
        let projects = project_keys(store, &views)?;
        let blockers = named(store, store.open_blockers(shown)?)?;
        let gates = store.holding_gates()?;
        Ok::<_, CliError>((ids.len(), views, projects, (blockers, gates)))
    })?;

    // Only the form printed is built: at thousands of rows, the other costs
    // as much as reading them.
    if json {
        let issues = views
            .iter()
            .map(|view| {
                let mut issue = IssueJson::of(view, &projects);
                issue.blocked_by = blockers.get(&view.id).map(Vec::as_slice);
                issue.gated_by = gates.get(&view.id).map(Vec::as_slice);
                issue.snoozed = view.snoozed(now_ms).is_some();
                issue
            })
            .collect();
        let shortlists = None;
        let findings = (findings.as_deref())
            .map(|found| crate::finding::all_json(&here.store, found))
            .transpose()?;
        return Listed {
            findings,
            issues,
            shortlists,
            snoozed: None,
            total,
        }
        .output();
    }
    let mut text = String::new();
    for view in &views {
        let _ = write!(text, "{}", line(view));
        let held = gates.get(&view.id).map_or(&[][..], Vec::as_slice);
        // A question asked before Gates waits through `waiting_on` alone.
        let asked = (view.waiting_on())
            .filter(|_| {
                crate::follow::open(view)
                    && !held
                        .iter()
                        .any(|gate| matches!(gate.gate, Gate::Human { .. }))
            })
            .map(|of| format!("a Gate {}", gate_wait(&Gate::Human { of: of.to_owned() })));
        let holders: Vec<String> = (blockers.get(&view.id).map(|found| joined(found)))
            .into_iter()
            .chain(held.iter().map(gate_holder))
            .chain(asked)
            .collect();
        if !holders.is_empty() {
            let _ = write!(text, "  [blocked by {}]", holders.join(", "));
        }
        if let Some(snooze) = view.snoozed(now_ms) {
            let _ = write!(text, "  [snoozed {}]", snooze_end(snooze));
        }
        text.push('\n');
    }
    if total == 0 {
        text.push_str("no Issues match\n");
    } else if views.len() < total {
        let _ = writeln!(text, "({} of {total} shown)", views.len());
    }
    if let (Some(path), Some(found)) = (&path, &findings) {
        crate::finding::path_section(&here.store, path, found, &mut text)?;
    }
    Ok(Output::new(text, Value::Null))
}

/// `args` with `tm list`'s filter words, by any of its names, moved after a `--`, in the order
/// typed, so clap reads a negated term such as `-type:spike` as a filter
/// word rather than a flag. A field given as a flag, such as `--parent TM-2`,
/// joins them as the term it means. Flags stay before it, each with the value
/// `cli` says it takes; other commands' arguments are returned as they are.
pub(crate) fn filter_last(cli: &mut clap::Command, args: Vec<OsString>) -> Vec<OsString> {
    let Some(at) = args
        .iter()
        .skip(1)
        .position(|arg| !arg.to_string_lossy().starts_with('-'))
        .map(|at| at + 1)
    else {
        return args;
    };
    let named = |name: &str| args[at] == name;
    let listing = cli
        .find_subcommand("list")
        .is_some_and(|list| named(list.get_name()) || list.get_all_aliases().any(named));
    if !listing {
        return args;
    }
    cli.build();
    let Some(list) = cli.find_subcommand("list") else {
        return args;
    };
    let takes_value = |word: &str| {
        list.get_arguments().any(|arg| {
            let long = arg.get_long().map(|long| format!("--{long}"));
            let short = arg.get_short().map(|short| format!("-{short}"));
            arg.get_action().takes_values() && [long, short].contains(&Some(word.to_owned()))
        })
    };
    let negated = |word: &str| {
        word.strip_prefix('-')
            .is_some_and(|term| !term.starts_with('-') && term.contains(':'))
    };
    let known = tm_core::filter::built_in_names();
    let own = |flag: &str| list.get_arguments().any(|arg| arg.get_long() == Some(flag));
    let filters = |word: &str| -> Option<String> {
        let flag = word.strip_prefix("--").filter(|flag| !own(flag))?;
        let name = match flag.replace('-', "_") {
            label if label == "label" => "labels".to_owned(),
            name => name,
        };
        known.contains(&name).then_some(name)
    };
    let mut rewritten = args[..=at].to_vec();
    let mut words = Vec::new();
    let mut rest = args[at + 1..].iter().peekable();
    while let Some(arg) = rest.next() {
        let word = arg.to_string_lossy();
        if word == "--" {
            words.extend(rest.by_ref().cloned());
        } else if word == "-" || negated(&word) || !word.starts_with('-') {
            words.push(arg.clone());
        } else if let Some((flag, value)) = arg.to_str().and_then(|word| word.split_once('='))
            && let Some(term) = filters(flag).and_then(|name| term(&name, value))
        {
            words.push(term.into());
        } else if let Some(name) = filters(&word)
            && let Some(value) = rest.peek().and_then(|next| next.to_str())
            && starts_a_value(value)
            && let Some(term) = term(&name, value)
        {
            rest.next();
            words.push(term.into());
        } else {
            rewritten.push(arg.clone());
            if takes_value(&word) {
                let value = rest.next_if(|next| !negated(&next.to_string_lossy()));
                rewritten.extend(value.cloned());
            }
        }
    }
    rewritten.push("--".into());
    rewritten.extend(words);
    rewritten
}

/// Whether `word` after a filter's flag is its value: not another flag, or a
/// term of its own.
fn starts_a_value(word: &str) -> bool {
    !word.starts_with('-') && !word.contains(':')
}

/// The filter term `name:value`, quoted when a space would end it; none for
/// no value, or one holding a quote, which would end the term early.
fn term(name: &str, value: &str) -> Option<String> {
    if value.is_empty() || value.contains('"') {
        None
    } else if value.contains(char::is_whitespace) {
        Some(format!("{name}:\"{value}\""))
    } else {
        Some(format!("{name}:{value}"))
    }
}

/// The matching ids. `@me` is the human, also when an Agent runs the
/// command; who that is is worked out only when the filter asks, since it
/// can mean running git.
fn find(here: &Here, filter: &str) -> Result<Vec<Uuid>, CliError> {
    match here.store.find(filter, Context { me: None }) {
        Err(StoreError::Filter(FilterError::NoIdentity { .. })) => {}
        other => return Ok(other?),
    }
    match identity::writer_in(here.env(), &here.found.dir) {
        Ok(identity) => {
            let me = identity.actor.for_whom();
            Ok(here.store.find(filter, Context { me: Some(me) })?)
        }
        Err(reason) => Err(CliError::new(
            "no_identity",
            format!("@me needs to know who you are: {reason}"),
        )),
    }
}

/// An Issue a listed one names, such as what it unblocks or is blocked by.
#[derive(Serialize)]
pub(crate) struct Named {
    id: Uuid,
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) readiness: Option<tm_core::link::Readiness>,
    /// For an Issue held back, the Link type that holds it.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub(crate) link_type: Option<String>,
}

impl Named {
    pub(crate) const fn id(&self) -> Uuid {
        self.id
    }
}

/// Each Issue's related Issues, by id and Key, reading each Issue once.
pub(crate) fn named(
    store: &Store,
    related: HashMap<Uuid, Vec<Uuid>>,
) -> Result<HashMap<Uuid, Vec<Named>>, CliError> {
    let ids: Vec<Uuid> = related
        .values()
        .flatten()
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let keys: HashMap<Uuid, Option<String>> = store
        .issues(&ids)?
        .into_iter()
        .map(|view| (view.id, view.key))
        .collect();
    Ok(related
        .into_iter()
        .map(|(issue, ids)| {
            let named = ids
                .into_iter()
                .map(|id| Named {
                    id,
                    key: keys.get(&id).cloned().flatten(),
                    link_type: None,
                    readiness: None,
                })
                .collect();
            (issue, named)
        })
        .collect())
}

pub(crate) fn joined(named: &[Named]) -> String {
    named
        .iter()
        .map(|named| {
            let key = tm_store::shown_key(named.key.as_deref(), named.id);
            match (&named.link_type, named.readiness) {
                (_, Some(tm_core::link::Readiness::OnFailure)) => format!("{key} if cancelled"),
                (Some(link_type), _) if link_type != tm_core::link::BLOCKS => {
                    format!("{key} via {link_type}")
                }
                _ => key,
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn gate_holder(gate: &tm_store::GateView) -> String {
    format!("a Gate {}", gate_wait(&gate.gate))
}

/// The key of each Project `views` belong to.
pub(crate) fn project_keys(
    store: &Store,
    views: &[IssueView],
) -> Result<HashMap<ProjectId, Option<String>>, CliError> {
    let mut projects = HashMap::new();
    for view in views {
        if let Entry::Vacant(entry) = projects.entry(view.project) {
            entry.insert(store.project_key(view.project)?);
        }
    }
    Ok(projects)
}

/// The name of the Short-list each of `views` is on, for those on one: `tm
/// next` passes them over for a session no list names (ADR 0016).
pub(crate) fn shortlists_of(
    store: &Store,
    views: &[IssueView],
) -> Result<HashMap<Uuid, String>, CliError> {
    let mut names: HashMap<&str, String> = HashMap::new();
    let mut on = HashMap::new();
    for view in views {
        let Some(list) = view.fields.get("shortlist").and_then(Value::as_str) else {
            continue;
        };
        let name = match names.entry(list) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => {
                let read = match Uuid::parse_str(list) {
                    Ok(id) => store.shortlist(id)?.and_then(|list| list.name),
                    Err(_) => None,
                };
                let name = printable(read.as_deref().unwrap_or("(unnamed)"));
                entry.insert(name).clone()
            }
        };
        on.insert(view.id, name);
    }
    Ok(on)
}

/// An Issue as a list gives it: `show`'s shape without parent and Claim.
pub(crate) fn issue_json(view: &IssueView, projects: &HashMap<ProjectId, Option<String>>) -> Value {
    let mut fields = view.fields.clone();
    fields.remove(RANK);
    let mut issue = json!({
        "id": view.id,
        "key": view.key,
        "project": projects.get(&view.project),
        "category": view.category,
        "fields": fields,
        "sets": view.sets,
    });
    if !view.violations.is_empty() {
        issue["violations"] = json!(view.violations);
    }
    issue
}

const RANK: &str = "shortlist_rank";

/// [`issue_json`] serialized as it is written, for lists of thousands: its
/// fields are in the order a JSON value sorts its keys, so the bytes are the
/// same.
#[derive(Serialize)]
pub(crate) struct IssueJson<'a> {
    /// Only `tm list` gives the open Issues blocking each.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) blocked_by: Option<&'a [Named]>,
    /// Only `tm list` gives the Gates holding each back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) gated_by: Option<&'a [tm_store::GateView]>,
    category: &'a Option<Category>,
    #[serde(serialize_with = "without_rank")]
    fields: &'a BTreeMap<String, Value>,
    id: Uuid,
    key: &'a Option<String>,
    project: Option<&'a Option<String>>,
    sets: &'a BTreeMap<String, BTreeMap<String, String>>,
    /// Only `tm list` marks a snoozed Issue.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) snoozed: bool,
    /// Only `tm ready` gives what each Issue would unblock.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) unblocks: Option<&'a [Named]>,
    #[serde(skip_serializing_if = "<[Violation]>::is_empty")]
    violations: &'a [Violation],
}

impl<'a> IssueJson<'a> {
    pub(crate) fn of(
        view: &'a IssueView,
        projects: &'a HashMap<ProjectId, Option<String>>,
    ) -> Self {
        Self {
            blocked_by: None,
            gated_by: None,
            category: &view.category,
            fields: &view.fields,
            id: view.id,
            key: &view.key,
            project: projects.get(&view.project),
            sets: &view.sets,
            snoozed: false,
            unblocks: None,
            violations: &view.violations,
        }
    }
}

/// An Issue's fields less its Short-list rank, an ordering key readers never
/// see (ADR 0016).
#[allow(clippy::trivially_copy_pass_by_ref)]
fn without_rank<S: Serializer>(
    fields: &&BTreeMap<String, Value>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(fields.iter().filter(|(name, _)| *name != RANK))
}

/// A list's JSON data, its keys in sorted order as for [`IssueJson`].
#[derive(Serialize)]
pub(crate) struct Listed<'a> {
    /// Only `tm list --path` gives the Findings on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) findings: Option<Value>,
    pub(crate) issues: Vec<IssueJson<'a>>,
    /// Only `tm ready` leads with the session's Short-lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) shortlists: Option<Vec<Value>>,
    /// Only `tm ready` counts what a snooze keeps out of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) snoozed: Option<Value>,
    pub(crate) total: usize,
}

impl Listed<'_> {
    pub(crate) fn output(&self) -> Result<Output, CliError> {
        serde_json::to_string(self)
            .map(Output::serialized)
            .map_err(|err| CliError::internal("serialize", err.to_string()))
    }
}

/// `KEY  status  priority  title`, the Key falling back to the id, on one
/// line whatever the title holds.
pub(crate) fn line(view: &IssueView) -> String {
    line_within(view, usize::MAX)
}

/// `text` cut to at most `bytes`, on a character boundary, ending in `…`.
pub(crate) fn cut(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    let room = bytes.saturating_sub('…'.len_utf8());
    let end = text
        .char_indices()
        .map(|(at, c)| at + c.len_utf8())
        .take_while(|end| *end <= room)
        .last()
        .unwrap_or(0);
    format!("{}…", &text[..end])
}

/// [`line`] with the printed title cut to at most `title_bytes`, on a
/// character boundary, ending in `…`.
pub(crate) fn line_within(view: &IssueView, title_bytes: usize) -> String {
    let field = |name: &str| view.fields.get(name).and_then(Value::as_str).unwrap_or("-");
    let title = cut(&printable(field("title")), title_bytes);
    let mut line = format!(
        "{}  {}  {}  {title}",
        view.shown_key(),
        field("status"),
        field("priority"),
    );
    match view.violations.len() {
        0 => {}
        1 => line.push_str("  (breaks the Scheme once)"),
        n => {
            let _ = write!(line, "  (breaks the Scheme {n} ways)");
        }
    }
    line
}

pub(crate) fn write_violations(text: &mut String, violations: &[Violation]) {
    for violation in violations {
        let _ = writeln!(text, "breaks the Scheme: {}", broken(violation));
    }
}

pub(crate) fn broken(violation: &Violation) -> String {
    match violation {
        Violation::MissingField { field } => format!("{field} is required"),
        Violation::MissingForStatus { status, field } => {
            format!("{} requires {field}", printable(status))
        }
        Violation::UnfilledTemplate { status, field } => format!(
            "{} requires {field}, which is still its type's Description template",
            printable(status)
        ),
        Violation::UncarriedField { field } => {
            format!("holds {field}, which its type does not carry")
        }
        Violation::StatusOutsideWorkflow => "its Status is not in its type's Workflow".to_owned(),
        Violation::ParentType {
            issue_type,
            parent_type,
        } => format!(
            "type {} may not be under type {}",
            printable(issue_type),
            printable(parent_type)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_json_serializes_as_the_value_it_builds() {
        let project = ProjectId::new();
        let view = IssueView {
            id: Uuid::now_v7(),
            key: Some("TM-1".into()),
            project,
            category: Some(Category::Active),
            fields: BTreeMap::from([
                ("title".into(), json!("a \"quoted\" title")),
                ("created".into(), json!(1_792_206_249_000_i64)),
                ("shortlist_rank".into(), json!("V")),
            ]),
            sets: BTreeMap::from([(
                "labels".into(),
                BTreeMap::from([("cli".into(), "CLI".into())]),
            )]),
            violations: vec![Violation::MissingField {
                field: "title".into(),
            }],
            active_since_snooze: false,
            parent_type: None,
        };
        let projects = HashMap::from([(project, Some("TM".to_owned()))]);
        let written = serde_json::to_string(&IssueJson::of(&view, &projects)).unwrap();
        assert_eq!(written, issue_json(&view, &projects).to_string());
        assert!(!written.contains("shortlist_rank"), "{written}");
    }

    #[test]
    fn filter_words_go_after_dashes_in_order_and_flags_keep_their_values() {
        use clap::CommandFactory;
        let rewrite = |line: &str| {
            let args = line.split(' ').map(OsString::from).collect();
            let rewritten = filter_last(&mut crate::Cli::command(), args);
            rewritten
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            rewrite("tm list status:todo -type:spike --limit 2 priority:low --json"),
            "tm list --limit 2 --json -- status:todo -type:spike priority:low"
        );
        assert_eq!(
            rewrite("tm --json list -labels:bug --limit=2 --all"),
            "tm --json list --limit=2 --all -- -labels:bug"
        );
        assert_eq!(
            rewrite("tm list -h --limt 2 -x"),
            "tm list -h --limt -x -- 2",
            "a word without a colon stays a flag for clap to judge"
        );
        assert_eq!(
            rewrite("tm list -type:task -- -category:done --limit"),
            "tm list -- -type:task -category:done --limit",
            "what follows the typed -- stays filter"
        );
        assert_eq!(
            rewrite("tm list --limit -type:task"),
            "tm list --limit -- -type:task",
            "a flag's missing value is not taken from the filter"
        );
        assert_eq!(
            rewrite("tm list --parent TM-2 --status=todo,done --label bug --limit 2"),
            "tm list --limit 2 -- parent:TM-2 status:todo,done labels:bug",
            "a field given as a flag is the term it means"
        );
        assert_eq!(
            rewrite("tm list --blocked-by TM-2 login --priority"),
            "tm list --priority -- blocked_by:TM-2 login",
            "one with no value stays a flag for clap to refuse"
        );
        assert_eq!(
            rewrite("tm list --status -type:task --assignee= --title a:b"),
            "tm list --status --assignee= --title -- -type:task a:b",
            "another term is not a value"
        );
        assert_eq!(
            rewrite("tm list -- --parent TM-2"),
            "tm list -- --parent TM-2"
        );
        assert_eq!(
            rewrite("tm list --status --all --sort updated --no parent"),
            "tm list --status --all -- sort:updated no:parent"
        );
        assert_eq!(
            rewrite("tm list --title say\"hi\" --type=\"x\""),
            "tm list --title --type=\"x\" -- say\"hi\"",
            "a value holding a quote is left for clap to refuse"
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let odd = OsString::from_vec(b"--title=caf\xe9".to_vec());
            let args = ["tm", "list"].map(OsString::from).into_iter();
            let args: Vec<OsString> = args.chain([odd.clone()]).collect();
            let rewritten = filter_last(&mut crate::Cli::command(), args);
            assert_eq!(rewritten[2], odd, "tm would search for other text");
        }
        assert_eq!(term("title", "a b").as_deref(), Some("title:\"a b\""));
        assert_eq!(term("title", "a \"b\" c"), None);
        assert_eq!(rewrite("tm list a:b - c:d"), "tm list -- a:b - c:d");
        assert_eq!(rewrite("tm show -type:task"), "tm show -type:task");
        assert_eq!(rewrite("tm --json"), "tm --json");
    }
}
