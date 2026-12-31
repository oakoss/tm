//! `tm show KEY --dev`: the branches and commits that name an Issue, read
//! from git when asked and stored nowhere.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};
use tm_core::ProjectId;
use uuid::Uuid;

use crate::error::CliError;
use crate::here::Here;
use crate::output::{Output, local_time, printable};
use crate::scan::{self, Named};

/// Adds what git at the working directory holds for the Issue `id`, shown as
/// `name`. Where git cannot be read a warning says so, and `dev` is null.
pub(crate) fn add(here: &Here, id: Uuid, name: &str, output: &mut Output) -> Result<(), CliError> {
    match read(here, id, &mut output.warnings) {
        Ok(dev) => {
            dev.write(name, &mut output.text);
            output.data["dev"] = dev.json();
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

struct Dev {
    /// The default branch, when git names one.
    default: Option<String>,
    branches: Vec<String>,
    commits: Vec<Naming>,
}

/// A commit with a `Closes` or `Refs` line for the Issue.
struct Naming {
    commit: String,
    at_ms: i64,
    subject: String,
    pr: Option<u64>,
    closes: bool,
    /// Whether it is on the default branch.
    merged: bool,
}

fn read(here: &Here, id: Uuid, warnings: &mut Vec<String>) -> Result<Dev, CliError> {
    let dir = &here.found.dir;
    if scan::shallow(dir)? {
        let warning = "this clone is shallow, so commits it lacks are not listed";
        warnings.push(warning.to_owned());
    }
    let default = match scan::default_branch(dir) {
        Ok(branch) => Some(branch),
        Err(err) if err.code == "no_branch" => {
            warnings.push(format!("no merged commits are listed: {}", err.message));
            None
        }
        Err(err) => return Err(err),
    };
    warnings.extend(default.iter().filter_map(|branch| branch.caveat.clone()));

    let mut issue = Wanted::new(here, id);
    let format = "--format=%(refname)";
    let refs = ["for-each-ref", format, "refs/heads", "refs/remotes"];
    let refs = scan::git(dir, &refs)?;
    let mut branches = Vec::new();
    for full in refs.lines() {
        if issue.on_branch(&scan::shown(full))? {
            branches.push(full);
        }
    }

    let mut commits = Vec::new();
    if !branches.is_empty() {
        let mut range = branches.clone();
        if let Some(default) = &default {
            range.extend(["--not", &default.full]);
        }
        issue.commits(&log(dir, &range)?, false, &mut commits, warnings)?;
    }
    if let Some(default) = &default {
        let log = log(dir, &[&default.full])?;
        issue.commits(&log, true, &mut commits, warnings)?;
    }
    Ok(Dev {
        default: default.map(|branch| branch.shown),
        branches: branches.into_iter().map(scan::shown).collect(),
        commits,
    })
}

/// The commits in `range` with a `Closes` or `Refs` line, newest first.
fn log(dir: &Path, range: &[&str]) -> Result<String, CliError> {
    let mut args = vec![
        "log",
        "--no-show-signature",
        "--encoding=UTF-8",
        "--extended-regexp",
        "--regexp-ignore-case",
        "--grep=^[[:space:]]*(closes|refs):?[[:space:]]",
        scan::FORMAT,
    ];
    args.extend(range);
    args.push("--");
    scan::git(dir, &args)
}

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

    /// Whether a branch's name holds a Key of the Issue. Its age proves
    /// nothing, unlike a commit's: a new branch starts at an old commit.
    fn on_branch(&mut self, branch: &str) -> Result<bool, CliError> {
        for part in branch.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
            let words: Vec<&str> = part.split('-').collect();
            for pair in words.windows(2) {
                let key = pair.join("-");
                let is_key = tm_core::project::parse_issue_key(&key.to_ascii_uppercase()).is_some();
                if is_key && self.named(&key)?.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Adds each commit of `log` that names the Issue to `found`.
    fn commits(
        &mut self,
        log: &str,
        merged: bool,
        found: &mut Vec<Naming>,
        warnings: &mut Vec<String>,
    ) -> Result<(), CliError> {
        for commit in scan::commits(log) {
            let commit = match commit {
                Ok(commit) => commit,
                Err(warning) => {
                    warnings.push(warning);
                    continue;
                }
            };
            let closes = self.lines("closes", &commit)?;
            if closes || self.lines("refs", &commit)? {
                found.push(Naming {
                    commit: commit.id.to_owned(),
                    at_ms: commit.at.saturating_mul(1000),
                    subject: commit.subject.trim().to_owned(),
                    pr: commit.pr(),
                    closes,
                    merged,
                });
            }
        }
        Ok(())
    }

    /// Whether a line of `commit` starting with `word` names the Issue.
    fn lines(&mut self, word: &str, commit: &scan::Commit) -> Result<bool, CliError> {
        for written in (commit.body.lines()).flat_map(|line| scan::keys(word, line).0) {
            if let Some(project) = self.named(written)?
                && !scan::predates(self.here, commit.at, project, Some(self.id))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Dev {
    fn json(&self) -> Value {
        let commits = self.commits.iter().map(|naming| {
            json!({
                "commit": naming.commit,
                "at_ms": naming.at_ms,
                "subject": naming.subject,
                "pr": naming.pr,
                "closes": naming.closes,
                "merged": naming.merged,
            })
        });
        json!({
            "default_branch": self.default,
            "branches": self.branches,
            "commits": commits.collect::<Vec<_>>(),
        })
    }

    fn write(&self, name: &str, text: &mut String) {
        if self.branches.is_empty() {
            let _ = writeln!(text, "Branches: none here is named for {name}");
        } else {
            let _ = writeln!(text, "Branches ({}):", self.branches.len());
            for branch in &self.branches {
                let _ = writeln!(text, "  {}", printable(branch));
            }
        }
        if self.commits.is_empty() {
            let none = "none here has a Closes or Refs line for";
            let _ = writeln!(text, "Commits: {none} {name}");
            return;
        }
        let _ = writeln!(text, "Commits ({}):", self.commits.len());
        for naming in &self.commits {
            let line = if naming.closes { "closes" } else { "refs  " };
            let at = local_time(naming.at_ms);
            let subject = printable(&naming.subject);
            let _ = write!(text, "  {}  {at}  {line}  {subject}", &naming.commit[..7]);
            if let Some(default) = self.default.as_ref().filter(|_| !naming.merged) {
                let _ = write!(text, "  (not on {})", printable(default));
            }
            text.push('\n');
        }
    }
}
