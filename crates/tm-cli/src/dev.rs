//! `tm show KEY --dev`: the branches and commits that name an Issue, read
//! from git when asked and stored nowhere.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};
use tm_core::ProjectId;
use uuid::Uuid;

use crate::error::CliError;
use crate::here::Here;
use crate::output::{Output, local_time, printable};
use crate::releases::{Releases, Ships};
use crate::scan::{self, Named};

/// Adds what git at the working directory holds for the Issue `id`. Where git
/// cannot be read a warning says so, and `dev` is null.
pub(crate) fn add(here: &Here, id: Uuid, output: &mut Output) -> Result<(), CliError> {
    match read(here, id) {
        Ok(dev) => {
            dev.write(&mut output.text);
            output.data["dev"] = dev.json();
            output.warnings.extend(dev.gaps);
            output.warnings.extend(dev.notes);
            Ok(())
        }
        Err(err) if err.code == "git_failed" => {
            let warning = format!("the branches and commits were not read: {}", err.message);
            output.warnings.push(warning);
            output.data["dev"] = Value::Null;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[derive(Default)]
struct Dev {
    /// The default branch, when git names one.
    default: Option<String>,
    branches: Vec<String>,
    commits: Vec<Naming>,
    /// What could not be read, so an empty list does not mean none.
    gaps: Vec<String>,
    /// Other warnings.
    notes: Vec<String>,
}

/// A commit with a `Closes` or `Refs` line for the Issue.
struct Naming {
    commit: String,
    at_ms: i64,
    subject: String,
    pr: Option<u64>,
    closes: bool,
    /// Whether it is on the default branch, when that is known.
    merged: Option<bool>,
    /// What it releases, for a merged one in a repo with bump files.
    ships: Option<Ships>,
}

fn read(here: &Here, id: Uuid) -> Result<Dev, CliError> {
    let dir = &here.found.dir;
    let mut dev = Dev::default();
    let shallow = scan::shallow(dir)?;
    if shallow {
        let gap = "this clone is shallow, so commits it lacks are not listed, some merges are not seen and no Release is named";
        dev.gaps.push(gap.to_owned());
    }
    let default = match scan::default_branch(dir) {
        Ok(branch) => Some(branch),
        Err(err) if err.code == "no_branch" => {
            let unknown = "only commits on its branches are listed, and not whether they merged";
            let fix = err.fix.map_or_default(|fix| format!("; {fix}"));
            dev.gaps.push(format!("{unknown}: {}{fix}", err.message));
            None
        }
        Err(err) => return Err(err),
    };
    dev.notes
        .extend(default.iter().filter_map(|branch| branch.caveat.clone()));

    let mut issue = Wanted::new(here, id);
    let (refs, unread) = scan::branches(dir)?;
    // With no default branch, the gap above names each already.
    if let Some(default) = &default {
        let missing = "a branch may be missing, since git said";
        let gaps = unread.iter().map(|said| format!("{missing}: {said}"));
        dev.gaps.extend(gaps);
        if default.lost_head {
            let gap = format!("some merges may not be seen, since {}", scan::LOST_HEAD);
            dev.gaps.push(gap);
        }
    }
    // A branch's age proves nothing, unlike a commit's: a new one starts at
    // an old commit.
    let mut branches = Vec::new();
    for full in refs.lines() {
        for key in scan::branch_keys(full) {
            if issue.named(&key)?.is_some() {
                branches.push(full);
                break;
            }
        }
    }

    if !branches.is_empty() {
        let mut range = branches.clone();
        if let Some(default) = &default {
            range.extend(["--not", &default.full]);
        }
        let merged = (default.is_some() && !shallow).then_some(false);
        issue.commits(&scan::log(dir, WORDS, &range)?, merged, &mut dev)?;
    }
    if let Some(default) = &default {
        let log = scan::log(dir, WORDS, &[&default.full])?;
        issue.commits(&log, Some(true), &mut dev)?;
        if !shallow {
            match dev.shipped(dir, &default.full) {
                Err(err) if err.code == "git_failed" => {
                    let gap = format!("no Release is named: {}", err.message);
                    dev.gaps.push(gap);
                }
                read => read?,
            }
        }
    }
    dev.commits.sort_by_key(|naming| Reverse(naming.at_ms));
    dev.default = default.map(|branch| branch.shown);
    dev.branches = branches.into_iter().map(scan::shown).collect();
    Ok(dev)
}

/// What a line naming an Issue starts with.
const WORDS: &str = "closes|refs";

/// The Issue looked for, with what each Key read so far names.
struct Wanted<'a> {
    here: &'a Here,
    id: Uuid,
    /// The Project of each Key that names the Issue.
    known: HashMap<String, Option<ProjectId>>,
}

impl<'a> Wanted<'a> {
    fn new(here: &'a Here, id: Uuid) -> Self {
        let known = HashMap::new();
        Self { here, id, known }
    }

    /// The Project of the Key `written`, when it names the Issue.
    fn named(&mut self, written: &str) -> Result<Option<ProjectId>, CliError> {
        if let Some(known) = self.known.get(written) {
            return Ok(*known);
        }
        let project = match scan::names(self.here, written)? {
            Some((project, Named::Issue(id))) if id == self.id => Some(project),
            _ => None,
        };
        self.known.insert(written.to_owned(), project);
        Ok(project)
    }

    /// Adds each commit of `log` that names the Issue to `dev`.
    fn commits(&mut self, log: &str, merged: Option<bool>, dev: &mut Dev) -> Result<(), CliError> {
        for commit in scan::commits(log) {
            let commit = match commit {
                Ok(commit) => commit,
                Err(gap) => {
                    dev.gaps.push(gap);
                    continue;
                }
            };
            let closes = self.line("closes", commit.body, commit.at)?;
            let named = closes || self.line("refs", commit.body, commit.at)?;
            if named {
                dev.commits.push(Naming {
                    commit: commit.id.to_owned(),
                    at_ms: commit.at.saturating_mul(1000),
                    subject: commit.subject.trim().to_owned(),
                    pr: commit.pr(),
                    closes,
                    merged,
                    ships: None,
                });
            }
            if !closes && self.line("closes", commit.subject, commit.at)?
                || !named && self.line("refs", commit.subject, commit.at)?
            {
                let unread = "a Closes or Refs in the subject is not read; put it in the body";
                dev.notes.push(format!("{}: {unread}", &commit.id[..7]));
            }
        }
        Ok(())
    }

    /// Whether a line of `text` starting with `word`, in a commit made at
    /// `at`, names the Issue.
    fn line(&mut self, word: &str, text: &str, at: i64) -> Result<bool, CliError> {
        for written in text.lines().flat_map(|line| scan::keys(word, line).0) {
            if let Some(project) = self.named(written)?
                && !scan::predates(self.here, at, project, Some(self.id))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Dev {
    /// Finds what each merged commit releases.
    fn shipped(&mut self, dir: &Path, default: &str) -> Result<(), CliError> {
        let merged = |naming: &&mut Naming| naming.merged == Some(true);
        let mut merged: Vec<&mut Naming> = self.commits.iter_mut().filter(merged).collect();
        if merged.is_empty() {
            return Ok(());
        }
        let Some(mut releases) = Releases::read(dir, default)? else {
            return Ok(());
        };
        let ids: Vec<&str> = merged.iter().map(|naming| naming.commit.as_str()).collect();
        let ships = releases.of(&ids)?;
        for (naming, ships) in merged.iter_mut().zip(ships) {
            naming.ships = Some(ships);
        }
        self.gaps.append(&mut releases.gaps);
        Ok(())
    }

    fn json(&self) -> Value {
        let commits = self.commits.iter().map(|naming| {
            json!({
                "commit": naming.commit,
                "at_ms": naming.at_ms,
                "subject": naming.subject,
                "pr": naming.pr,
                "closes": naming.closes,
                "merged": naming.merged,
                "ships": naming.ships.as_ref().map(Ships::json),
            })
        });
        json!({
            "default_branch": self.default,
            "branches": self.branches,
            "commits": commits.collect::<Vec<_>>(),
            "partial": !self.gaps.is_empty(),
        })
    }

    fn write(&self, text: &mut String) {
        let partial = "none found, but not everything could be read";
        if !self.branches.is_empty() {
            let _ = writeln!(text, "Branches ({}):", self.branches.len());
            for branch in &self.branches {
                let _ = writeln!(text, "  {}", printable(branch));
            }
        } else if self.gaps.is_empty() {
            let _ = writeln!(text, "Branches: none here is named for it");
        } else {
            let _ = writeln!(text, "Branches: {partial}");
        }

        let default = printable(self.default.as_deref().unwrap_or_default());
        if !self.commits.is_empty() {
            let _ = writeln!(text, "Commits ({}):", self.commits.len());
        } else if self.gaps.is_empty() {
            let none = "or a branch named for it has a Closes or Refs line for it";
            let _ = writeln!(text, "Commits: none on {default} {none}");
        } else {
            let _ = writeln!(text, "Commits: {partial}");
        }
        for naming in &self.commits {
            let line = if naming.closes { "closes" } else { "refs  " };
            let at = local_time(naming.at_ms);
            let subject = printable(&naming.subject);
            let _ = write!(text, "  {}  {at}  {line}  {subject}", &naming.commit[..7]);
            if naming.merged == Some(false) {
                let _ = write!(text, "  (not on {default})");
            }
            text.push('\n');
            if let Some(ships) = &naming.ships {
                let _ = writeln!(text, "           {}", ships.said());
            }
        }
    }
}
