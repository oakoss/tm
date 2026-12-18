//! The Scheme a repo directory was last read with, so a change tm never saw,
//! by a pull, a branch switch or a hand edit, is told once (design.md, Health).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tm_store::scheme_file::{self, Texts};

use crate::doctor::{self, Unchecked};
use crate::here::{self, Here};
use crate::scheme_edit::Layer;
use crate::{instructions, scheme_check};

/// Set when `main::someone_reads`; any other command would spend the one
/// notice unseen.
static READ: AtomicBool = AtomicBool::new(false);

const NOTICE: &str = "the Scheme changed since tm last read it here";

pub(crate) fn read_by_someone() {
    READ.store(true, Ordering::Relaxed);
}

pub(crate) fn is_notice(warning: &str) -> bool {
    warning.starts_with(NOTICE)
}

/// Both layers' texts as last read in one repo directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Seen {
    workspace: Option<String>,
    repo: Option<String>,
}

impl Seen {
    fn of(texts: &Texts) -> Self {
        Self {
            workspace: texts.workspace.1.clone(),
            repo: texts.repo.as_ref().and_then(|(_, text)| text.clone()),
        }
    }

    fn texts(&self, now: &Texts) -> Texts {
        Texts {
            workspace: (now.workspace.0.clone(), self.workspace.clone()),
            repo: (now.repo.as_ref()).map(|(path, _)| (path.clone(), self.repo.clone())),
        }
    }
}

/// Every repo directory's [`Seen`], by directory: worktrees on other
/// branches share a Workspace. Kept in the Workspace, which tm owns.
type Book = BTreeMap<String, Seen>;

fn path(dir: &Path) -> PathBuf {
    dir.join("schemes-seen.json")
}

/// The notice for a Scheme changed since this directory last read it, if a
/// reader will see it, recording what was read so it is told once. A first
/// read, or a change no resolved Scheme shows, is recorded quietly; a change
/// that cannot be checked now is not recorded, so a command that can tells
/// it. Nothing here fails the command.
pub(crate) fn notice(here: &Here) -> Option<String> {
    if !READ.load(Ordering::Relaxed) {
        return None;
    }
    let texts = scheme_file::read_texts(&here.workspace.dir, Some(&here.found.dir)).ok()?;
    let now = Seen::of(&texts);
    let key = here.found.dir.to_str()?.to_owned();
    let mut book = book(&here.workspace.dir)?;
    let before = book.get(&key).cloned();
    if before.as_ref() == Some(&now) {
        return None;
    }
    let change = match before {
        Some(before) => changed(here, &before.texts(&texts), &texts),
        None => Change::Same,
    };
    let told = match change {
        Change::Same => None,
        Change::Told(notice) => Some(notice),
        Change::Unchecked(notice) => return notice,
    };
    book.insert(key, now);
    record(&here.workspace.dir, &book);
    told
}

enum Change {
    Same,
    Told(String),
    /// Left unrecorded so a command that can check it tells it; a notice
    /// when it waits on something only the person can fix.
    Unchecked(Option<String>),
}

/// Records a confirmed write to `layer`'s file, which held `was`. Only an
/// entry still at `was` takes the new text, so one that was behind keeps its
/// own notice; the Workspace's file is every directory's.
pub(crate) fn seen(here: &Here, layer: Layer, was: Option<&str>) {
    let Ok(texts) = scheme_file::read_texts(&here.workspace.dir, Some(&here.found.dir)) else {
        return;
    };
    let (Some(key), Some(mut book)) = (here.found.dir.to_str(), book(&here.workspace.dir)) else {
        return;
    };
    let now = Seen::of(&texts);
    let own = book.entry(key.to_owned()).or_insert_with(|| now.clone());
    if matches!(layer, Layer::Repo) && own.repo.as_deref() == was {
        own.repo.clone_from(&now.repo);
    }
    if matches!(layer, Layer::Workspace) {
        for entry in book.values_mut() {
            if entry.workspace.as_deref() == was {
                entry.workspace.clone_from(&now.workspace);
            }
        }
    }
    record(&here.workspace.dir, &book);
}

/// The book in `dir`, empty when there is none or it does not parse, so a
/// damaged book is replaced rather than ending the notices; `None` when it
/// cannot be read.
fn book(dir: &Path) -> Option<Book> {
    match fs::read(path(dir)) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(err) if err.kind() == ErrorKind::NotFound => Some(Book::new()),
        Err(_) => None,
    }
}

/// Writes `book` whole. Two commands writing at once can drop one entry,
/// which costs that directory one notice told again.
fn record(dir: &Path, book: &Book) {
    let file = path(dir);
    if let Ok(text) = serde_json::to_string(book) {
        let _ = instructions::write(&file, &text, !file.exists());
    }
}

/// What `before` turned into `after` comes to: `Same` also when `before` no
/// longer resolves, so it is replaced.
fn changed(here: &Here, before: &Texts, after: &Texts) -> Change {
    let (mapped, _) = here::mapping(&here.found, &here.cwd);
    // What each mapped Project ends up with, whichever file says it.
    let effective = |texts: &Texts| {
        let all = texts.resolve_all(&mapped)?;
        Ok::<_, scheme_file::SchemeFileError>(
            (mapped.iter())
                .map(|key| all.clone().of(key).scheme)
                .collect::<Vec<_>>(),
        )
    };
    let Ok(resolved) = effective(before) else {
        return Change::Same;
    };
    match effective(after) {
        Ok(now) if now == resolved => return Change::Same,
        Ok(_) => {}
        Err(_) => return Change::Unchecked(None),
    }
    let read = match doctor::scoped(here) {
        Ok(read) => read,
        Err(why @ Unchecked::Unmapped) => {
            let why = why.reason();
            return Change::Unchecked(Some(format!("{NOTICE}; tm doctor cannot check it {why}")));
        }
        Err(Unchecked::Store(_)) => return Change::Unchecked(None),
    };
    let Ok((_, data)) = scheme_check::preview(here, &read, before, after) else {
        return Change::Unchecked(None);
    };
    let Some(projects) = data["projects"].as_array() else {
        return Change::Unchecked(None);
    };
    let added: Vec<&str> = (projects.iter())
        .filter_map(|project| project["adds"].as_array())
        .flatten()
        .filter_map(|rule| rule["issues"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let issues = added.iter().collect::<BTreeSet<_>>().len();
    Change::Told(match added.len() {
        0 => format!("{NOTICE}; it breaks no Issue"),
        violations => format!(
            "{NOTICE}: {violations} new Violation{} on {issues} Issue{}; tm doctor lists them",
            plural(violations),
            plural(issues),
        ),
    })
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}
