//! `tm scheme check`: what a Scheme change would do to the Issues of the
//! Projects this repo maps, before it takes effect (design.md, Health).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tm_core::Scheme;
use tm_core::link::Readiness;
use tm_core::scheme::Category;
use tm_core::violation::Violation;
use tm_store::scheme_file::{self, SchemeFileError, Shape, Texts};
use tm_store::{Direction, IssueView, Store};
use uuid::Uuid;

use crate::doctor::{self, RepoIssues};
use crate::error::CliError;
use crate::here::{self, Here};
use crate::list;
use crate::output::{Output, printable};
use crate::scheme_edit::{self, Judged, Layer};

/// The Scheme to compare with the one in effect.
pub(crate) enum Candidate {
    /// A file taking the place of the layer whose shape it has.
    File(PathBuf),
    /// The repo file as `REF` holds it, as the Scheme before the working tree's.
    Against(String),
}

/// The Issues of each rule, by Key.
type ByRule = BTreeMap<Violation, Vec<String>>;

/// Each Link type whose readiness changes, from and to, with the Issues by
/// Key its Links point at.
type ByLinkType = BTreeMap<String, (Readiness, Readiness, Vec<String>)>;

/// What changing one Project's Scheme from `before` to `after` does.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Change {
    pub(crate) adds: ByRule,
    pub(crate) mends: ByRule,
    /// Fields `after` no longer defines, with the Issues holding a value.
    pub(crate) dropped: Vec<(String, Vec<String>)>,
    /// Types `after` no longer defines, with the Issues of each.
    pub(crate) types: BTreeMap<String, Vec<String>>,
    /// Statuses `after` takes out of an Issue's Workflow, with the Issues in each.
    pub(crate) statuses: BTreeMap<String, Vec<String>>,
    /// The Issues that fit `before` and break `after`.
    pub(crate) broken: Vec<String>,
    /// Link types whose readiness `after` changes, with the open Issues
    /// their Links point at: what they stop or start holding back.
    pub(crate) links: ByLinkType,
    /// Cycles of held Links `after` makes hold, by Key from a source back.
    pub(crate) cycles: Vec<Vec<String>>,
}

impl Change {
    fn is_empty(&self) -> bool {
        self.adds.is_empty()
            && self.mends.is_empty()
            && self.dropped.is_empty()
            && self.types.is_empty()
            && self.statuses.is_empty()
            && self.links.is_empty()
            && self.cycles.is_empty()
    }
}

/// Whether `scheme` places `issue` as finished. An Issue read past a broken
/// Scheme file has its category from the built-in Scheme instead.
fn finished(scheme: &Scheme, issue: &IssueView) -> bool {
    let status = issue.fields.get("status").and_then(Value::as_str);
    let category = (issue.issue_type().zip(status))
        .and_then(|(issue_type, status)| scheme.category(issue_type, status));
    matches!(category, Some(Category::Done | Category::Cancelled))
}

/// The Link types whose readiness differs between `before` and `after`, a
/// type either lacks reading as `none`, with the open Issues of `issues`
/// their Links point at.
fn link_changes(
    store: &Store,
    (before, after): (&Scheme, &Scheme),
    issues: &[&IssueView],
) -> Result<ByLinkType, CliError> {
    let readiness = |scheme: &Scheme, id: &str| {
        scheme
            .link_type(id)
            .map_or(Readiness::None, |named| named.readiness)
    };
    let ids: BTreeSet<String> = (before.link_types().iter())
        .chain(after.link_types().iter())
        .map(|named| named.id.to_owned())
        .collect();
    let changed: BTreeMap<String, (Readiness, Readiness)> = ids
        .into_iter()
        .map(|id| {
            let pair = (readiness(before, &id), readiness(after, &id));
            (id, pair)
        })
        .filter(|(_, (was, will))| was != will)
        .collect();
    let mut links = BTreeMap::new();
    if changed.is_empty() {
        return Ok(links);
    }
    for issue in issues {
        if finished(after, issue) {
            continue;
        }
        for link in store.links(issue.id)? {
            if link.direction == Direction::Inward
                && let Some(&(was, will)) = changed.get(&link.link_type)
            {
                let (_, _, held): &mut (_, _, Vec<String>) = links
                    .entry(link.link_type.clone())
                    .or_insert((was, will, Vec::new()));
                if !held.contains(&issue.shown_key()) {
                    held.push(issue.shown_key());
                }
            }
        }
    }
    Ok(links)
}

/// The cycles of Links that `after` makes hold and no write checked, each
/// by Key from a Link's source around and back, once each.
fn new_cycles(
    store: &Store,
    (before, after): (&Scheme, &Scheme),
    (issues, open): (&[&IssueView], &HashSet<Uuid>),
) -> Result<Vec<Vec<String>>, CliError> {
    let readiness = |scheme: &Scheme, id: &str| {
        scheme
            .link_type(id)
            .map_or(Readiness::None, |named| named.readiness)
    };
    let mut seen: BTreeSet<Vec<Uuid>> = BTreeSet::new();
    let mut cycles = Vec::new();
    for issue in issues {
        for link in store.links(issue.id)? {
            let will = readiness(after, &link.link_type);
            if link.direction != Direction::Outward
                || will == Readiness::None
                || readiness(before, &link.link_type) == will
            {
                continue;
            }
            let held = (issue.id, link.link_type.as_str(), link.other);
            let Some(path) = store.held_cycle(after, held, open)? else {
                continue;
            };
            if store.held_cycle(before, held, open)?.is_some() {
                continue;
            }
            let mut members = path.clone();
            members.sort();
            members.dedup();
            if seen.insert(members) {
                let keys = store.issues(&path)?;
                let key = |id: &Uuid| {
                    let view = keys.iter().find(|view| view.id == *id);
                    tm_store::shown_key(view.and_then(|view| view.key.as_deref()), *id)
                };
                cycles.push(path.iter().map(key).collect());
            }
        }
    }
    Ok(cycles)
}

/// Each Issue of `issues` judged under `before` and `after`.
pub(crate) fn compare(before: &Scheme, after: &Scheme, issues: &[&IssueView]) -> Change {
    let mut change = Change::default();
    for issue in issues {
        let (was, will) = (issue.judged(before, None), issue.judged(after, None));
        if was.is_empty() && !will.is_empty() {
            change.broken.push(issue.shown_key());
        }
        let status = issue.fields.get("status").and_then(Value::as_str);
        if let Some(issue_type) = issue.issue_type() {
            if before.issue_type(issue_type).is_some() && after.issue_type(issue_type).is_none() {
                (change.types.entry(issue_type.to_owned()).or_default()).push(issue.shown_key());
            } else if let Some(status) = status
                && before.category(issue_type, status).is_some()
                && after.category(issue_type, status).is_none()
            {
                (change.statuses.entry(status.to_owned()).or_default()).push(issue.shown_key());
            }
        }
        for (from, to, into) in [
            (&was, &will, &mut change.adds),
            (&will, &was, &mut change.mends),
        ] {
            for violation in to.iter().filter(|violation| !from.contains(violation)) {
                into.entry(violation.clone())
                    .or_default()
                    .push(issue.shown_key());
            }
        }
    }
    for field in &before.fields {
        if after.fields.iter().any(|kept| kept.name == field.name) {
            continue;
        }
        let holding: Vec<String> = issues
            .iter()
            .filter(|issue| issue.holds(&field.name))
            .map(|issue| issue.shown_key())
            .collect();
        if !holding.is_empty() {
            change.dropped.push((field.name.clone(), holding));
        }
    }
    change
}

pub(crate) fn run(candidate: &Candidate) -> Result<Output, CliError> {
    // Past a Scheme file that cannot be used, since judging its repair is what
    // a person or an Agent needs then.
    let (here, _) = here::read_past_scheme()?;
    match checked(&here, candidate) {
        Ok(mut output) => {
            output.warnings = here.warnings;
            Ok(output)
        }
        Err(err) => Err(err.warned(here.warnings)),
    }
}

/// The Issues a Scheme change is checked against, or why there are none.
pub(crate) fn scoped(here: &Here) -> Result<RepoIssues, CliError> {
    doctor::scoped(here).map_err(|why| {
        CliError::new(
            "not_checked",
            format!("the Scheme change is not checked {}", why.reason()),
        )
    })
}

/// What changing the Scheme from `before` to `after` does to `read`, as
/// text and JSON.
pub(crate) fn preview(
    here: &Here,
    read: &RepoIssues,
    before: &Texts,
    after: &Texts,
) -> Result<(String, Value), CliError> {
    let changes = changes(here, read, before, after)?;
    Ok((text(read, &changes), json(read, &changes)))
}

fn checked(here: &Here, candidate: &Candidate) -> Result<Output, CliError> {
    let read = scoped(here)?;
    let (texts, unreadable) =
        scheme_file::read_texts_past(&here.workspace.dir, Some(&here.found.dir));
    let fault = first_fault(here, &texts, &unreadable);
    let fault = fault.as_ref();
    let (judged, change, line) = match candidate {
        Candidate::File(path) => {
            let text = fs::read_to_string(path).map_err(|err| {
                CliError::new("io", format!("{}: cannot be read: {err}", path.display()))
                    .with("path", path.display().to_string())
            })?;
            let layer = replaces(&texts, fault, &text);
            let judged = replacing(here, (layer, fault), (&texts, &unreadable), (path, &text))?;
            let shown = path.display().to_string();
            let whose = match layer {
                Layer::Repo => "repo's",
                Layer::Workspace => "Workspace's",
            };
            let line = format!("{} in place of the {whose} Scheme file:", printable(&shown));
            (judged, json!({ "file": shown, "layer": whose }), line)
        }
        Candidate::Against(rev) => {
            if let Some(fault) = fault {
                return Err(here::unusable(fault.clone()));
            }
            let line = format!(
                "the repo's Scheme file at {}, then as the working tree holds it:",
                printable(rev)
            );
            let before = at_rev(here, texts.clone(), rev)?;
            (since(here, &before, texts), json!({ "against": rev }), line)
        }
    };
    let (text, mut data) = preview(here, &read, &judged.before, &judged.after)?;
    data["change"] = change;
    let fault = |fault: &SchemeFileError| {
        let path = fault.path.display().to_string();
        json!({ "path": path, "line": fault.line, "message": fault.message })
    };
    if let Some((broken, against)) = &judged.broken {
        data["broken"] = fault(broken);
        data["compared_with"] = json!(against.id());
    }
    if let Some(next) = &judged.next {
        data["repair_next"] = fault(next);
    }
    let next = "judges without the repo's file; if yours removed what it needs, put that back, else \
                repair it next";
    Ok(Output::new(
        format!("{line}\n{}{text}", judged.lead(next)),
        data,
    ))
}

/// The fault to repair first, if any: the Workspace's file's before the
/// repo's, which builds on it.
fn first_fault(
    here: &Here,
    texts: &Texts,
    unreadable: &[SchemeFileError],
) -> Option<SchemeFileError> {
    let (mapped, _) = here::mapping(&here.found, &here.cwd);
    (unreadable.iter())
        .find(|fault| fault.path == texts.workspace.0)
        .cloned()
        .or_else(|| texts.resolve_all(&mapped).err())
        .or_else(|| unreadable.first().cloned())
}

/// The layer whose file one holding `text` takes the place of. One without
/// tables takes the broken file's place when there is one.
fn replaces(texts: &Texts, fault: Option<&SchemeFileError>, text: &str) -> Layer {
    match (Shape::of(text), fault) {
        (Shape::Repo, _) => Layer::Repo,
        (Shape::Empty, Some(fault)) if fault.path != texts.workspace.0 => Layer::Repo,
        (Shape::Empty | Shape::Workspace, _) => Layer::Workspace,
    }
}

/// `texts` with `text`, from `path`, as `layer`'s file. When the other file is
/// the broken one, that is refused until it is repaired, unless this change is
/// what repairs it, as giving back a type the repo's file uses does; a file
/// that cannot be read is never repaired so.
fn replacing(
    here: &Here,
    (layer, fault): (Layer, Option<&SchemeFileError>),
    (texts, unreadable): (&Texts, &[SchemeFileError]),
    (path, text): (&Path, &str),
) -> Result<Judged, CliError> {
    let after = scheme_edit::replaced(texts, layer, (path, Some(text)));
    let (mapped, _) = here::mapping(&here.found, &here.cwd);
    let resolved = after.resolve_all(&mapped).err();
    let elsewhere = fault
        .filter(|fault| (fault.path == texts.workspace.0) != matches!(layer, Layer::Workspace));
    // A repo file may use what the Workspace's defines, so nothing can be told
    // of one while that fails.
    let waits = elsewhere.is_some() && matches!(layer, Layer::Repo);
    if let Some(own) = (resolved.as_ref()).filter(|own| own.path == path && !waits) {
        return Err(own.clone().into());
    }
    if let Some(fault) = elsewhere {
        if resolved.is_none() && !unreadable.contains(fault) {
            return Ok(scheme_edit::judged(
                here,
                (Layer::Repo, Some(fault)),
                texts,
                after,
            ));
        }
        let mut err = here::unusable(fault.clone());
        err.message.push_str("; repair that file first");
        return Err(err);
    }
    let mut judged = scheme_edit::judged(here, (layer, fault), texts, after);
    // Read as absent, so nothing else says the repo's file still fails.
    let unread = (unreadable.iter()).find(|other| Some(*other) != fault);
    judged.next = judged.next.or(unread.cloned());
    match resolved {
        // The other file worked until this change, so its fault is this one's.
        Some(other) if judged.next.is_none() => {
            let mut err = CliError::from(other);
            let file = printable(&path.display().to_string());
            let _ = write!(err.message, "; {file} removes what that file needs");
            Err(err)
        }
        _ => Ok(judged),
    }
}

/// `before`, holding a commit's repo file, against `after`.
fn since(here: &Here, before: &Texts, after: Texts) -> Judged {
    let (mapped, _) = here::mapping(&here.found, &here.cwd);
    let fault = before.resolve_as_read(&mapped).err();
    scheme_edit::judged(here, (Layer::Repo, fault.as_ref()), before, after)
}

/// `texts` with the repo file as `rev` holds it, read as the working tree's
/// is: a regular file of UTF-8, else no layer when a part of its path is
/// absent or a file, else refused.
fn at_rev(here: &Here, mut texts: Texts, rev: &str) -> Result<Texts, CliError> {
    let dir = &here.found.dir;
    let commit = commit_of(dir, rev)?;
    // Each part of the path, relative to the repo file's directory, where git
    // runs: a link or submodule on the way would list nothing below it.
    let parts: Vec<&str> = (scheme_file::REPO_FILE.match_indices('/'))
        .map(|(at, _)| &scheme_file::REPO_FILE[..at])
        .chain([scheme_file::REPO_FILE])
        .collect();
    let refused = |part: &str, what: &str| {
        let spec = format!("{rev}:./{part}");
        CliError::new(
            "invalid_scheme",
            format!("{spec} is {what} at that commit, not a Scheme file"),
        )
        .with("path", spec)
    };
    let mut text = None;
    for part in &parts {
        let last = *part == scheme_file::REPO_FILE;
        // A directory named to ls-tree lists its children, so a part's own
        // entry is read from its parent's listing.
        let parent = (part.rsplit_once('/')).map_or("./".to_owned(), |(up, _)| format!("{up}/"));
        let listing = crate::scan::git(dir, &["ls-tree", commit.as_str(), "--", &parent])?;
        let (mut entry, mut cased) = (None, None);
        for line in listing.lines() {
            // "<mode> <type> <object>\t<path>"
            let (head, path) = line.split_once('\t').ok_or_else(|| {
                CliError::new("git_failed", format!("git ls-tree printed {line:?}"))
            })?;
            if path == *part {
                entry = Some(head.split(' ').collect::<Vec<_>>());
            } else if path.eq_ignore_ascii_case(part) {
                cased = Some(path);
            }
        }
        // A filesystem that ignores case reads it as the working tree's file.
        if let (None, Some(other)) = (&entry, cased) {
            return Err(refused(other, &format!("another case of {part}")));
        }
        match (entry.as_deref(), last) {
            // Absent, or a file where a directory would be: no Scheme file.
            (None, _) | (Some(["100644" | "100755", "blob", _]), false) => break,
            (Some(["040000", "tree", _]), false) => {}
            (Some(["040000", ..]), _) => return Err(refused(part, "a directory")),
            (Some(["120000", ..]), _) => return Err(refused(part, "a symbolic link")),
            (Some(["160000", ..]), _) => return Err(refused(part, "a submodule")),
            (Some(["100644" | "100755", "blob", object]), true) => {
                let args = ["cat-file", "blob", object];
                let output = crate::scan::git_output(dir, &args)?;
                if !output.status.success() {
                    return Err(crate::scan::git_failed(&args, &output));
                }
                let read = String::from_utf8(output.stdout);
                text = Some(read.map_err(|_| refused(part, "not UTF-8 text"))?);
            }
            (Some(other), _) => {
                let other = other.join(" ");
                return Err(CliError::new(
                    "git_failed",
                    format!("git ls-tree printed {other:?} for {part}"),
                ));
            }
        }
    }
    let spec = format!("{rev}:./{}", scheme_file::REPO_FILE);
    texts.repo = Some((PathBuf::from(spec), text));
    Ok(texts)
}

/// The commit `rev` names. One `git rev-parse` cannot resolve to a commit is
/// `not_found` only when `rev` names nothing at all.
fn commit_of(dir: &Path, rev: &str) -> Result<String, CliError> {
    let peeled = format!("{rev}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", peeled.as_str()];
    let output = crate::scan::git_output(dir, &args)?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    }
    if output.status.code() != Some(1) {
        return Err(crate::scan::git_failed(&args, &output));
    }
    let args = ["rev-parse", "--verify", "--quiet", rev];
    let named = crate::scan::git_output(dir, &args)?;
    if named.status.success() {
        let object = String::from_utf8_lossy(&named.stdout).trim().to_owned();
        return Err(CliError::new(
            "git_failed",
            format!("{rev} names {object}, which is not a commit git can read"),
        )
        .with("rev", rev));
    }
    Err(CliError::new("not_found", format!("git knows no commit {rev}")).with("rev", rev))
}

/// Each Project of `read`, by key, with what changing its Scheme does.
fn changes(
    here: &Here,
    read: &RepoIssues,
    before: &Texts,
    after: &Texts,
) -> Result<Vec<(String, Change)>, CliError> {
    let (mapped, key) = here::mapping(&here.found, &here.cwd);
    let before = here::by_project(&here.store, (before.resolve_as_read(&mapped)?, key.clone()))?;
    let after = here::by_project(&here.store, (after.resolve_all(&mapped)?, key))?;
    // Only open Issues wait, so only they can be stuck in a cycle, which can
    // cross Projects.
    let open: HashSet<Uuid> = (here.store.every_issue()?.into_iter())
        .filter(|view| {
            !finished(after.of(view.project), view)
                && view.fields.get("archived") != Some(&serde_json::json!(true))
        })
        .map(|view| view.id)
        .collect();
    read.projects
        .iter()
        .map(|(project, key)| {
            let issues: Vec<&IssueView> = (read.issues.iter())
                .filter(|issue| issue.project == *project)
                .collect();
            let schemes = (&**before.of(*project), &**after.of(*project));
            let mut change = compare(schemes.0, schemes.1, &issues);
            change.links = link_changes(&here.store, schemes, &issues)?;
            change.cycles = new_cycles(&here.store, schemes, (&issues, &open))?;
            Ok((key.clone(), change))
        })
        .collect()
}

fn text(read: &RepoIssues, changes: &[(String, Change)]) -> String {
    let mut text = String::new();
    for (project, change) in changes {
        if change.is_empty() {
            let _ = writeln!(text, "{project}: no Issue changes");
            continue;
        }
        let _ = match change.broken.len() {
            0 => writeln!(text, "{project}: makes no Issue non-conforming"),
            1 => writeln!(text, "{project}: makes 1 Issue non-conforming"),
            n => writeln!(text, "{project}: makes {n} Issues non-conforming"),
        };
        for (word, by_rule) in [("adds", &change.adds), ("mends", &change.mends)] {
            for (violation, issues) in by_rule {
                let rule = list::broken(violation);
                let _ = writeln!(text, "  {word}  {rule}: {}", issues.join(", "));
            }
        }
        let one = |issues: &[String], single: &str, plural: &str| {
            let verb = if issues.len() == 1 { single } else { plural };
            format!("{} {verb}", issues.join(", "))
        };
        for (field, issues) in &change.dropped {
            let held = one(issues, "holds", "hold");
            let _ = writeln!(text, "  drops field {}, which {held}", printable(field));
        }
        for (issue_type, issues) in &change.types {
            let are = one(issues, "is", "are");
            let _ = writeln!(
                text,
                "  removes type {}, which {are}",
                printable(issue_type)
            );
        }
        for (status, issues) in &change.statuses {
            let are = one(issues, "is in", "are in");
            let _ = writeln!(
                text,
                "  takes status {} out of its Workflow, which {are}",
                printable(status)
            );
        }
        for (link_type, (was, will, issues)) in &change.links {
            let issues = issues.join(", ");
            let _ = match (was, will) {
                (_, Readiness::None) => {
                    writeln!(text, "  stops Link type {link_type} holding back {issues}")
                }
                (Readiness::None, _) => {
                    writeln!(text, "  makes Link type {link_type} hold back {issues}")
                }
                _ => writeln!(
                    text,
                    "  changes how Link type {link_type} holds back {issues}, from {} to {}",
                    was.id(),
                    will.id()
                ),
            };
        }
        for cycle in &change.cycles {
            let _ = writeln!(
                text,
                "  holds back a cycle no Issue in it can leave: {}",
                cycle.join(" -> ")
            );
        }
    }
    if let Some(line) = doctor::unchecked_line(read) {
        let _ = writeln!(text, "{line}");
    }
    text
}

fn json(read: &RepoIssues, changes: &[(String, Change)]) -> Value {
    let rules = |by_rule: &ByRule| -> Vec<Value> {
        by_rule
            .iter()
            .map(|(violation, issues)| {
                let mut rule = json!(violation);
                rule["issues"] = json!(issues);
                rule
            })
            .collect()
    };
    let projects: Vec<Value> = changes
        .iter()
        .map(|(project, change)| {
            json!({
                "project": project,
                "adds": rules(&change.adds),
                "mends": rules(&change.mends),
                "dropped_fields": change.dropped.iter()
                    .map(|(field, issues)| json!({ "field": field, "issues": issues }))
                    .collect::<Vec<_>>(),
                "removed_types": change.types.iter()
                    .map(|(id, issues)| json!({ "type": id, "issues": issues }))
                    .collect::<Vec<_>>(),
                "removed_statuses": change.statuses.iter()
                    .map(|(id, issues)| json!({ "status": id, "issues": issues }))
                    .collect::<Vec<_>>(),
                "made_non_conforming": change.broken,
                "cycles": change.cycles,
                "link_types": change.links.iter()
                    .map(|(id, (was, will, issues))| json!({
                        "type": id,
                        "before": was,
                        "after": will,
                        "issues": issues,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "projects": projects, "unchecked": read.unchecked })
}
