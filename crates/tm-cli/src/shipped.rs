//! `tm shipped`: the Issues merged and not released yet, or those one
//! Release holds, by Component. Read from git when asked and stored nowhere.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};
use tm_core::scheme::Category;
use tm_store::IssueView;
use uuid::Uuid;

use crate::error::CliError;
use crate::here;
use crate::output::{Output, printable};
use crate::releases::{Level, Releases, Ships, State};
use crate::scan::{self, Lines};

/// A merged commit that names an Issue.
struct Merged {
    commit: String,
    pr: Option<u64>,
    /// The Issues it names, and whether it closes each.
    issues: Vec<(Uuid, bool)>,
    /// What to say of lines of it that name none.
    notes: Vec<String>,
}

impl Merged {
    fn said(&self) -> String {
        match self.pr {
            Some(pr) => format!("#{pr}"),
            None => self.commit[..7].to_owned(),
        }
    }
}

/// One commit's part in an Issue's row: its place in the merged commits.
struct Part {
    at: usize,
    closes: bool,
    level: Level,
    state: State,
}

/// Issues, newest first, each with what its commits add.
type Rows<T> = Vec<(Uuid, Vec<T>)>;

fn add<T>(rows: &mut Rows<T>, id: Uuid, part: T) {
    match rows.iter_mut().find(|(row, _)| *row == id) {
        Some((_, parts)) => parts.push(part),
        None => rows.push((id, vec![part])),
    }
}

pub(crate) fn run(release: Option<&str>) -> Result<Output, CliError> {
    let here = here::read()?;
    let dir = &here.found.dir;
    if scan::shallow(dir)? {
        let message = "this clone is shallow, so what its commits release cannot be told";
        return Err(CliError::new("shallow_clone", message).fix("git fetch --unshallow"));
    }
    let branch = scan::default_branch(dir)?;
    let shown = printable(&branch.shown);
    let Some(mut releases) = Releases::read(dir, &branch.full)? else {
        let message = format!(
            "{shown} has no .changeset folder, so no bump file says what its commits release"
        );
        return Err(CliError::new("no_bump_files", message));
    };
    if let Some(release) = release {
        let gaps = releases.gaps.clone();
        releases.check(release).map_err(|err| err.warned(gaps))?;
    }

    let mut gaps: Vec<String> = branch.doubts().collect();
    let merged = merged(
        dir,
        &mut Lines::new(&here),
        &branch.full,
        release,
        &mut gaps,
    )?;
    let ids: Vec<&str> = merged.iter().map(|one| one.commit.as_str()).collect();
    let ships = releases.of(&ids)?;
    let listed = Listed::of(&merged, ships, release, &mut releases);
    gaps.append(&mut releases.gaps);

    let views = here.store.issues(&listed.issues())?;
    let found = Found {
        release,
        branch: &shown,
        partial: !gaps.is_empty(),
        merged,
        listed,
        views: views.into_iter().map(|view| (view.id, view)).collect(),
    };
    let mut output = Output::new(found.text(), found.json());
    output.warnings = here.warnings;
    output.warnings.extend(branch.caveat);
    output.warnings.extend(gaps);
    output.warnings.extend(found.listed.notes);
    Ok(output)
}

/// The commits on the branch `default`, and those `release` holds besides,
/// with a line that names an Issue, or that tries to, newest first.
fn merged(
    dir: &Path,
    lines: &mut Lines,
    default: &str,
    release: Option<&str>,
    gaps: &mut Vec<String>,
) -> Result<Vec<Merged>, CliError> {
    // A Release may be tagged on a branch never merged back.
    let tag = release.map(|release| format!("refs/tags/{release}"));
    let range: Vec<&str> = [default].into_iter().chain(tag.as_deref()).collect();
    let log = scan::log(dir, scan::NAMING, &range)?;
    let mut merged = Vec::new();
    for commit in scan::commits(&log) {
        let commit = match commit {
            Ok(commit) => commit,
            Err(gap) => {
                gaps.push(gap);
                continue;
            }
        };
        let closes = lines.named("closes", commit.body, commit.at, None)?;
        let refs = lines.named("refs", commit.body, commit.at, None)?;
        let refs = refs.into_iter().filter(|id| !closes.contains(id));
        let refs: Vec<(Uuid, bool)> = refs.map(|id| (id, false)).collect();
        let mut issues: Vec<(Uuid, bool)> = closes.into_iter().map(|id| (id, true)).collect();
        issues.extend(refs);
        let mut in_subject = false;
        for word in ["closes", "refs"] {
            let unread = lines.named(word, commit.subject, commit.at, None)?;
            let told = |id: &Uuid| issues.iter().any(|(one, _)| one == id);
            in_subject |= !unread.iter().all(told);
        }
        let mut notes = std::mem::take(&mut lines.unknown);
        notes.extend(in_subject.then(|| scan::IN_SUBJECT.to_owned()));
        if !issues.is_empty() || !notes.is_empty() {
            merged.push(Merged {
                commit: commit.id.to_owned(),
                pr: commit.pr(),
                issues,
                notes,
            });
        }
    }
    Ok(merged)
}

/// Where each Issue belongs, by its commits that belong with the Release asked
/// for, or for none, with what is not released ([`Releases::has`]).
#[derive(Default)]
struct Listed {
    components: BTreeMap<String, Rows<Part>>,
    /// Issues with a bump file that cannot be read, and their commits.
    unread: Rows<usize>,
    /// Issues whose commits have no bump file that releases anything.
    no_bump: Rows<usize>,
    /// The Issues that one of those commits closes.
    closed: BTreeSet<Uuid>,
    notes: Vec<String>,
}

impl Listed {
    fn of(
        merged: &[Merged],
        ships: Vec<Ships>,
        release: Option<&str>,
        releases: &mut Releases,
    ) -> Self {
        let mut listed = Self::default();
        for (at, (one, ships)) in merged.iter().zip(ships).enumerate() {
            if !releases.has(release, &one.commit, &ships) {
                continue;
            }
            let notes = one.notes.iter();
            let notes = notes.map(|note| format!("{}: {note}", &one.commit[..7]));
            listed.notes.extend(notes);
            for gap in ships.gaps {
                releases.gap(gap);
            }
            if one.issues.is_empty() {
                continue;
            }
            let closed = one.issues.iter().filter(|(_, closes)| *closes);
            listed.closed.extend(closed.map(|(id, _)| *id));
            let others = if ships.unread > 0 {
                Some(&mut listed.unread)
            } else if ships.components.is_empty() {
                Some(&mut listed.no_bump)
            } else {
                None
            };
            if let Some(others) = others {
                for (id, _) in &one.issues {
                    add(others, *id, at);
                }
            }
            for component in ships.components {
                if !releases.lists(release, &component.state) {
                    continue;
                }
                let rows = listed.components.entry(component.name).or_default();
                for (id, closes) in &one.issues {
                    let part = Part {
                        at,
                        closes: *closes,
                        level: component.level,
                        state: component.state.clone(),
                    };
                    add(rows, *id, part);
                }
            }
        }
        let rows = listed.components.values().flatten().map(|(id, _)| *id);
        let told: BTreeSet<Uuid> = rows
            .chain(listed.unread.iter().map(|(id, _)| *id))
            .collect();
        listed.no_bump.retain(|(id, _)| !told.contains(id));
        listed
    }

    fn issues(&self) -> Vec<Uuid> {
        let rows = self.components.values().flatten().map(|(id, _)| *id);
        let others = self.unread.iter().chain(&self.no_bump).map(|(id, _)| *id);
        let issues: BTreeSet<Uuid> = rows.chain(others).collect();
        issues.into_iter().collect()
    }
}

struct Found<'a> {
    release: Option<&'a str>,
    branch: &'a str,
    /// Something could not be read, so an empty list does not mean none.
    partial: bool,
    merged: Vec<Merged>,
    listed: Listed,
    views: HashMap<Uuid, IssueView>,
}

impl Found<'_> {
    fn field(&self, id: Uuid, field: &str) -> Option<&str> {
        self.views.get(&id)?.fields.get(field)?.as_str()
    }

    fn key(&self, id: Uuid) -> String {
        let view = self.views.get(&id);
        view.map_or_else(|| id.to_string(), IssueView::shown_key)
    }

    fn heading(&self) -> String {
        let (branch, release) = (self.branch, self.release.map(printable));
        let found = !self.listed.components.is_empty();
        let but = if self.partial {
            ", but not everything could be read"
        } else {
            ""
        };
        match release {
            None if found => format!("Merged on {branch} and not released yet\n"),
            None => format!("found nothing merged on {branch} that waits for a Release{but}\n"),
            Some(release) if found => format!("Shipped in {release}\n"),
            Some(release) => {
                format!("found no Issue with a bump file that shipped in {release}{but}\n")
            }
        }
    }

    fn text(&self) -> String {
        let mut text = self.heading();
        for (component, rows) in &self.listed.components {
            let level = highest(rows.iter().flat_map(|(_, parts)| parts));
            let count = counted(rows.len());
            let _ = writeln!(text, "\n{} ({level}): {count}", printable(component));
            for (id, parts) in rows {
                let title = printable(self.field(*id, "title").unwrap_or_default());
                let (key, level) = (self.key(*id), highest(parts));
                let commits = parts.iter().map(|part| self.merged[part.at].said());
                let commits = commits.collect::<Vec<_>>().join(", ");
                let part = if self.listed.closed.contains(id) {
                    ""
                } else {
                    "part of it, "
                };
                // It shipped all the same.
                let category = self.views.get(id).and_then(|view| view.category);
                let cancelled = if category == Some(Category::Cancelled) {
                    "cancelled, "
                } else {
                    ""
                };
                let _ = write!(
                    text,
                    "  {key}  {level}  {title}  ({cancelled}{part}{commits})"
                );
                let unsure = parts.iter().find_map(|part| unsure(&part.state));
                let _ = writeln!(text, "{}", unsure.unwrap_or_default());
            }
        }
        let when = match self.release {
            Some(_) => "first in this Release",
            None => "merged since the last Release",
        };
        for (rows, what) in [
            (&self.listed.unread, "with a bump file that cannot be read"),
            (&self.listed.no_bump, "with no version bump asked for"),
        ] {
            if !rows.is_empty() {
                let keys: Vec<String> = rows.iter().map(|(id, _)| self.key(*id)).collect();
                let (count, keys) = (counted(keys.len()), keys.join(", "));
                let _ = writeln!(text, "\n{count} {when} {what}: {keys}");
            }
        }
        text
    }

    fn json(&self) -> Value {
        let issue = |id: Uuid, commits: Vec<Value>| {
            json!({
                "id": id,
                "key": self.views.get(&id).and_then(|view| view.key.as_deref()),
                "title": self.field(id, "title"),
                "status": self.field(id, "status"),
                "closed": self.listed.closed.contains(&id),
                "commits": commits,
            })
        };
        let commit = |at: usize, closes: bool| {
            let merged = &self.merged[at];
            json!({ "commit": merged.commit, "pr": merged.pr, "closes": closes })
        };
        let components = self.listed.components.iter().map(|(component, rows)| {
            let issues = rows.iter().map(|(id, parts)| {
                let commits = parts.iter().map(|part| {
                    let mut commit = commit(part.at, part.closes);
                    commit["level"] = json!(part.level.name());
                    commit["state"] = json!(part.state.name());
                    commit
                });
                let mut issue = issue(*id, commits.collect());
                issue["level"] = json!(highest(parts));
                issue
            });
            json!({
                "component": component,
                "level": highest(rows.iter().flat_map(|(_, parts)| parts)),
                "issues": issues.collect::<Vec<_>>(),
            })
        });
        let others = |rows: &Rows<usize>| {
            let issues = rows.iter().map(|(id, commits)| {
                let commits = commits.iter().map(|at| {
                    let closes = self.merged[*at].issues.contains(&(*id, true));
                    commit(*at, closes)
                });
                issue(*id, commits.collect())
            });
            issues.collect::<Vec<_>>()
        };
        json!({
            "release": self.release,
            "branch": self.branch,
            "partial": self.partial,
            "components": components.collect::<Vec<_>>(),
            "unread": others(&self.listed.unread),
            "no_bump": others(&self.listed.no_bump),
        })
    }
}

fn counted(issues: usize) -> String {
    match issues {
        1 => "1 Issue".to_owned(),
        _ => format!("{issues} Issues"),
    }
}

fn highest<'a>(parts: impl IntoIterator<Item = &'a Part>) -> &'static str {
    let level = parts.into_iter().map(|part| part.level).max();
    level.map_or("none", Level::name)
}

/// What to add to a row that may be released after all.
fn unsure(state: &State) -> Option<&'static str> {
    match state {
        State::Gone => Some(
            "  its bump file is gone or names it no more, so git fetch --tags may show it released",
        ),
        State::Unknown => Some("  unknown, since git cannot read a tag or a bump file"),
        State::Waiting | State::Released(_) => None,
    }
}
