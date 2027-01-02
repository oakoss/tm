//! `tm git scan`: moves each Issue a `Closes` line names to done once its
//! commit is on the default branch, and comments where it shipped. tm only
//! reads git here.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};
use tm_core::scheme::Category;
use tm_core::{Actor, Change, ProjectId};
use tm_store::{Draft, WriteOptions};
use uuid::Uuid;

use crate::error::CliError;
use crate::fields::set;
use crate::follow;
use crate::here::{self, Here};
use crate::output::{Output, printable, short};

/// A `Closes` line on the default branch.
#[derive(Debug, PartialEq, Eq)]
struct Closing {
    key: String,
    /// The Key as the line wrote it, which may be an imported tracker's id.
    written: String,
    commit: String,
    /// The commit's committer time, in Unix seconds.
    at: i64,
    /// The pull request a squash merge's subject names, such as `(#55)`.
    pr: Option<u64>,
}

impl Closing {
    /// The commit, shortened, and its pull request, as output names them.
    fn shipped(&self) -> String {
        self.with_commit(&self.commit[..7])
    }

    fn with_commit(&self, commit: &str) -> String {
        match self.pr {
            Some(pr) => format!("{commit}, #{pr}"),
            None => commit.to_owned(),
        }
    }
}

/// The ref merged work lands on, as this clone last fetched it.
pub(crate) struct Branch {
    /// The full ref, so a tag of the same name cannot shadow it.
    pub(crate) full: String,
    pub(crate) shown: String,
    /// Why commits on it may not be merged yet, when they may not.
    pub(crate) caveat: Option<String>,
    /// What git said of each ref it could not read that may have been chosen.
    unread: Vec<String>,
    /// origin/HEAD is set but unusable, and nothing in `unread` says why.
    pub(crate) lost_head: bool,
}

pub(crate) const LOST_HEAD: &str = "origin/HEAD points at no branch git can read (to set it again: git fetch origin; git remote set-head origin --auto)";

impl Branch {
    /// Why this may be the wrong branch.
    pub(crate) fn doubts(&self) -> impl Iterator<Item = String> + '_ {
        let unread = self.unread.iter().map(|said| format!("git said: {said}"));
        unread.chain(self.lost_head.then(|| LOST_HEAD.to_owned()))
    }
}

/// What a scan says, built up an Issue at a time.
#[derive(Default)]
struct Report {
    text: String,
    warnings: Vec<String>,
    moved: Vec<Value>,
    failed: Vec<Value>,
    next: Vec<String>,
    dry_run: bool,
}

impl Report {
    fn fail(&mut self, closing: &Closing, err: &CliError) {
        let (key, shipped) = (&closing.key, closing.shipped());
        let mut warning = format!("{key} was not moved for {shipped}: {}", err.message);
        if let Some(fix) = &err.fix {
            let _ = write!(warning, "; {fix}");
        }
        self.warnings.push(warning);
        let mut failed = json!({ "key": key, "commit": closing.commit, "error": err.code });
        for detail in ["allowed", "target", "fields"] {
            if let Some(value) = err.details.get(detail) {
                failed[detail] = value.clone();
            }
        }
        if let Some(fix) = &err.fix {
            failed["fix"] = json!(fix);
        }
        self.failed.push(failed);
    }
}

pub(crate) fn run(dry_run: bool) -> Result<Output, CliError> {
    here::write(|here| write(here, dry_run))
}

fn write(here: &mut Here, dry_run: bool) -> Result<(Output, Vec<String>), CliError> {
    let identity = here.writer()?;
    let dir = here.found.dir.clone();
    let branch = default_branch(&dir)?;
    let log = log(&dir, "closes", &["--reverse", &branch.full])?;
    let mut report = Report {
        dry_run,
        ..Report::default()
    };
    report.warnings.extend(branch.caveat.clone());
    for why in branch.doubts() {
        let warning = format!("Closes lines may be missed, since {why}");
        report.warnings.push(warning);
    }
    if shallow(&dir)? {
        let warning = "this clone is shallow, so Closes lines in commits it lacks are not seen";
        report.warnings.push(warning.into());
    }
    let (closings, unread) = closings(&log);
    report.warnings.extend(unread);
    for (id, closings) in by_issue(here, closings, &mut report.warnings)? {
        // Each Issue is its own batch, so one that fails leaves the others
        // written and reported.
        let fresh = match fresh(here, id, &closings) {
            Ok(fresh) => fresh,
            Err(err) => {
                report.fail(&closings[0], &err);
                continue;
            }
        };
        let Some(first) = fresh.first() else {
            continue;
        };
        if let Err(err) = close(here, &identity.actor, id, &fresh, &mut report) {
            report.fail(first, &err);
        }
    }
    let shown = printable(&branch.shown);
    if !report.failed.is_empty() {
        let count = report.failed.len();
        let _ = writeln!(report.text, "{count} not moved; the warnings say why");
    } else if report.moved.is_empty() {
        let nothing = "nothing to move: no new Closes line on";
        let _ = writeln!(report.text, "{nothing} {shown} names an open Issue");
    }
    if dry_run {
        let _ = writeln!(report.text, "dry run: nothing was written");
    }
    let data = json!({
        "dry_run": dry_run,
        "branch": branch.shown,
        "moved": report.moved,
        "failed": report.failed,
        "next": report.next,
    });
    let mut output = Output::new(report.text, data);
    output.warnings = report.warnings;
    Ok((output, identity.warnings))
}

/// `closings` grouped by the Issue each Key names, so an old Key and the one
/// a renamed Project gave it count as one Issue; first-seen order is kept.
fn by_issue(
    here: &Here,
    closings: Vec<Closing>,
    warnings: &mut Vec<String>,
) -> Result<Vec<(Uuid, Vec<Closing>)>, CliError> {
    let mut grouped: Vec<(Uuid, Vec<Closing>)> = Vec::new();
    for closing in closings {
        let Some(id) = named(here, &closing, warnings)? else {
            continue;
        };
        match grouped.iter_mut().find(|(issue, _)| *issue == id) {
            Some((_, group)) => group.push(closing),
            None => grouped.push((id, vec![closing])),
        }
    }
    Ok(grouped)
}

/// What a Key written in git names here.
#[derive(Clone, Copy)]
pub(crate) enum Named {
    Issue(Uuid),
    Nothing,
    /// More than one Issue was imported from an id written so.
    Several,
}

/// What a Key `written` in git names, with the Project its prefix is of;
/// `None` for a Key of no Project here, which belongs to some other tracker.
/// An id an import came from names the Issue it became. A commit's Key needs
/// [`predates`] asked too.
pub(crate) fn names(here: &Here, written: &str) -> Result<Option<(ProjectId, Named)>, CliError> {
    let (prefix, _) = written.rsplit_once('-').unwrap_or_default();
    let Some(project) = here.store.project_by_key(prefix)? else {
        return Ok(None);
    };
    let named = match here.store.issues_imported_as(written)?.as_slice() {
        [imported] => Named::Issue(*imported),
        [] => match here.store.issue_by_key(written)? {
            Some(id) => Named::Issue(id),
            None => Named::Nothing,
        },
        _ => Named::Several,
    };
    Ok(Some((project, named)))
}

/// Whether a commit at `at` seconds was written before `project` or `issue`,
/// and so cannot mean it: its line is another tracker's id.
pub(crate) fn predates(
    here: &Here,
    at: i64,
    project: ProjectId,
    issue: Option<Uuid>,
) -> Result<bool, CliError> {
    let before = |created_ms: i64| written_before(at, created_ms);
    if here.store.project_created_ms(project)?.is_some_and(before) {
        return Ok(true);
    }
    let view = issue.map(|id| here.store.issue(id)).transpose()?.flatten();
    let created = view.and_then(|view| view.fields.get("created").and_then(Value::as_i64));
    Ok(created.is_some_and(before))
}

/// Why a Key a commit writes names no one Issue.
const NOTHING: &str = "is no Issue";
const SEVERAL: &str = "more than one imported Issue came from that id";

pub(crate) const IN_SUBJECT: &str =
    "a Closes or Refs in the subject is not read; put it in the body";

/// What a line that names an Issue starts with, for [`log`].
pub(crate) const NAMING: &str = "closes|refs";

/// Which Issues the lines of commits name, by the rules of [`names`] and
/// [`predates`], with what each Key read so far names.
pub(crate) struct Lines<'a> {
    here: &'a Here,
    known: HashMap<String, Option<(ProjectId, Named)>>,
    /// What was written for a Key that names no one Issue, and why not.
    pub(crate) unknown: Vec<String>,
}

impl<'a> Lines<'a> {
    pub(crate) fn new(here: &'a Here) -> Self {
        Self {
            here,
            known: HashMap::new(),
            unknown: Vec::new(),
        }
    }

    fn read(&mut self, written: &str) -> Result<Option<(ProjectId, Named)>, CliError> {
        if let Some(known) = self.known.get(written) {
            return Ok(*known);
        }
        let named = names(self.here, written)?;
        self.known.insert(written.to_owned(), named);
        Ok(named)
    }

    /// The Issue the Key `written` names, whenever it was written.
    pub(crate) fn issue(&mut self, written: &str) -> Result<Option<Uuid>, CliError> {
        Ok(match self.read(written)? {
            Some((_, Named::Issue(id))) => Some(id),
            _ => None,
        })
    }

    /// The Issues that lines of `text` starting with `word` name, in a commit
    /// made at `at`; with `only`, no other Key is looked at.
    pub(crate) fn named(
        &mut self,
        word: &str,
        text: &str,
        at: i64,
        only: Option<Uuid>,
    ) -> Result<Vec<Uuid>, CliError> {
        let mut issues = Vec::new();
        for written in text.lines().flat_map(|line| keys(word, line).0) {
            let Some((project, named)) = self.read(written)? else {
                continue;
            };
            let id = match named {
                Named::Issue(id) => Some(id),
                Named::Nothing | Named::Several => None,
            };
            let passed = only.is_some_and(|only| id != Some(only));
            if passed || predates(self.here, at, project, id)? {
                continue;
            }
            match named {
                Named::Issue(id) if issues.contains(&id) => {}
                Named::Issue(id) => issues.push(id),
                Named::Nothing => {
                    let key = written.to_ascii_uppercase();
                    self.unknown.push(format!("{key} {NOTHING}"));
                }
                Named::Several => {
                    let written = printable(written);
                    self.unknown
                        .push(format!("{written} is unclear: {SEVERAL}"));
                }
            }
        }
        Ok(issues)
    }
}

/// The Issue `closing` names, if it can close one.
fn named(
    here: &Here,
    closing: &Closing,
    warnings: &mut Vec<String>,
) -> Result<Option<Uuid>, CliError> {
    let Some((project, named)) = names(here, &closing.written)? else {
        return Ok(None);
    };
    let issue = match named {
        Named::Issue(id) => Some(id),
        Named::Nothing | Named::Several => None,
    };
    if predates(here, closing.at, project, issue)? {
        return Ok(None);
    }
    let shipped = closing.shipped();
    match named {
        Named::Issue(_) => {}
        Named::Nothing => {
            let key = &closing.key;
            warnings.push(format!("{shipped} closes {key}, which {NOTHING}"));
        }
        Named::Several => {
            let written = printable(&closing.written);
            warnings.push(format!(
                "{shipped} closes {written}, but {SEVERAL}, so none moved"
            ));
        }
    }
    Ok(issue)
}

/// Whether a commit at `at` seconds was written before `created_ms`. git
/// keeps whole seconds, so a commit in the creation's second is not.
fn written_before(at: i64, created_ms: i64) -> bool {
    at.saturating_add(1).saturating_mul(1000) <= created_ms
}

/// The commits of `closings` no scan's comment on `id` records yet, each
/// once, oldest first. The record is how a later scan leaves an Issue alone
/// that an undo or a reopen took back; a retracted one still counts.
fn fresh<'a>(here: &Here, id: Uuid, closings: &'a [Closing]) -> Result<Vec<&'a Closing>, CliError> {
    let records: Vec<String> = (here.store.comments(id)?.into_iter())
        .map(|comment| comment.body)
        .filter(|body| body.starts_with(RECORD))
        .collect();
    let mut seen = BTreeSet::new();
    Ok(closings
        .iter()
        .filter(|closing| !records.iter().any(|r| r.contains(&closing.commit)))
        .filter(|closing| seen.insert(closing.commit.as_str()))
        .collect())
}

/// How a scan's comment begins.
const RECORD: &str = "shipped in ";

/// Moves the Issue `id` to done for the first of `fresh`, recording the rest
/// with it. A finished or archived Issue is left alone.
fn close(
    here: &mut Here,
    actor: &Actor,
    id: Uuid,
    fresh: &[&Closing],
    report: &mut Report,
) -> Result<(), CliError> {
    let Some((first, also)) = fresh.split_first() else {
        return Ok(());
    };
    let Some(view) = here.store.issue(id)? else {
        let key = &first.key;
        let message = format!("{key} has a Key but no Issue; tm doctor checks the store");
        return Err(CliError::new("not_found", message));
    };
    if follow::archived(&view) {
        return Ok(());
    }
    let shipped = first.shipped();
    let name = view.shown_key();
    match view.category {
        Some(Category::Done) => return Ok(()),
        Some(Category::Cancelled) => {
            let warning = format!("{name} is cancelled, so {shipped} closing it moved nothing");
            report.warnings.push(warning);
            return Ok(());
        }
        _ => {}
    }
    let issue_type = view.issue_type().unwrap_or_default();
    let scheme = here.store.schemes().of(view.project);
    let from = view.fields.get("status").and_then(Value::as_str);
    let done = match follow::first(scheme, issue_type, from, Category::Done) {
        Ok(done) => done,
        // Left where it is, uncounted as scanned, so a later scan retries.
        Err(no) => {
            let refusal = match &no.allowed {
                Some(allowed) => CliError::new("invalid_value", no.told())
                    .with("field", "status")
                    .with("allowed", allowed.clone()),
                None => CliError::new("no_done_status", no.told()),
            };
            return Err(refusal);
        }
    };
    // Checked here too, so a dry run reports the refusal the write would make.
    let lacking = view.lacking(scheme, &done);
    if !lacking.is_empty() {
        let short = crate::fields::Lacking::of(scheme, &view, &lacking);
        let fix = ["tm", "edit", name.as_str()]
            .map(crate::fields::quoted)
            .into_iter()
            .chain(short.placeholders());
        let message = format!(
            "{done} requires {}; give them and the next scan moves it",
            short.named()
        );
        return Err(CliError::new("missing_fields", message)
            .with("target", done)
            .with("fields", short.described())
            .fix(fix.collect::<Vec<_>>().join(" ")));
    }
    let mut record = format!("{RECORD}{}", first.with_commit(&first.commit));
    for closing in also {
        let commit = closing.with_commit(&closing.commit);
        let _ = write!(record, "; also closed by {commit}");
    }
    let changes = [set("status", json!(done)), Change::Comment { body: record }];
    let drafts = changes
        .into_iter()
        .map(|change| Draft {
            actor: actor.clone(),
            project: view.project,
            subject: id,
            change,
        })
        .collect();
    let batch = if report.dry_run {
        None
    } else {
        // A merged Closes line says the work is done, whoever holds it.
        let unguarded = (false, &WriteOptions::default());
        let written = here
            .store
            .finish(actor, (view.project, id), drafts, unguarded)?;
        let ops = here.passing(written);
        Some(ops[0].op_id)
    };
    let before = view.fields.get("status").and_then(Value::as_str);
    let from = printable(before.unwrap_or("(none)"));
    let _ = writeln!(report.text, "{name}  status: {from} → {done}  ({shipped})");
    report.moved.push(json!({
        "id": id,
        "key": view.key,
        "from": before,
        "to": done,
        "commit": first.commit,
        "pr": first.pr,
        "batch": batch,
    }));
    if let Some(batch) = batch {
        landed(here, actor, (id, &name), batch, report);
    }
    Ok(())
}

/// The undo command and parent hint for a batch that has landed. Its write
/// is done, so a check that fails only warns.
fn landed(here: &Here, actor: &Actor, (id, name): (Uuid, &str), batch: Uuid, report: &mut Report) {
    let unknown = |what: &str, err: &str| format!("{name} moved, but {what} is unknown: {err}");
    match here.store.can_undo(batch) {
        Ok(true) => {
            let _ = writeln!(report.text, "{name}: undo with tm undo {}", short(batch));
        }
        Ok(false) => {}
        Err(err) => {
            let warning = unknown("whether it can be undone", &err.to_string());
            report.warnings.push(warning);
        }
    }
    match follow::next(&here.store, id, &mut report.warnings) {
        Ok(Some((message, commands))) => {
            let _ = writeln!(report.text, "{message}");
            report.next.extend(commands);
        }
        Ok(None) => {}
        Err(err) => {
            let warning = unknown("whether its parent is done", &err.to_string());
            report.warnings.push(warning);
        }
    }
    match here.takeovers(actor, Some(batch)) {
        Ok(takeovers) => {
            let warnings = takeovers.into_iter().map(|(_, warning)| warning);
            report.warnings.extend(warnings);
        }
        Err(err) => {
            let what = "whether another Agent took over your Claims";
            report.warnings.push(unknown(what, &err.message));
        }
    }
}

/// The remote's default branch when it is known, else a local `main` or
/// `master` by its upstream, else that local branch. tm fetches nothing.
pub(crate) fn default_branch(dir: &Path) -> Result<Branch, CliError> {
    let head = "refs/remotes/origin/HEAD";
    let names = ["refs/heads/main", "refs/heads/master"];
    let format = "--format=%(refname) %(symref) %(upstream) %(upstream:track)";
    // git names a damaged ref only when asked for it: origin/HEAD is left out
    // without a word when the branch it points at is damaged.
    let remote = ["refs/remotes/origin/main", "refs/remotes/origin/master"];
    let asked = [head, names[0], names[1], remote[0], remote[1]];
    let (refs, mut unread) = refs(dir, format, &asked)?;
    // A pattern also matches refs below it, such as refs/heads/main/wip.
    let lines: Vec<Vec<&str>> = refs.lines().map(words).collect();
    let line_of = |name: &str| lines.iter().find(|parts| parts.first() == Some(&name));
    // A damaged local master is never what was missed: main comes first, and
    // with neither to read, `no_branch` names it.
    unread.retain(|said| !said.contains(names[1]));
    let origin = line_of(head).and_then(|parts| parts.get(1).copied());
    if let Some(full) = origin.filter(|full| !full.is_empty()) {
        return Ok(Branch {
            shown: shown(full),
            full: full.to_owned(),
            caveat: None,
            unread: Vec::new(),
            lost_head: false,
        });
    }
    if let Some(parts) = names.iter().find_map(|name| line_of(name)) {
        // is_symref costs tm prime 8 ms, so only with one of origin's refs listed.
        let mut lost_head = of_origin(&refs)
            && !unread.iter().any(|said| of_origin(said))
            && (line_of(head).is_some() || is_symref(dir, head)?);
        if lost_head {
            // A damaged branch of origin's is why, or blocks setting it again.
            let damaged = branches(dir)?.1.into_iter();
            unread.extend(damaged.filter(|said| of_origin(said)));
            lost_head = !unread.iter().any(|said| of_origin(said));
        }
        let (local, upstream) = (parts[0], parts.get(2).copied().unwrap_or_default());
        let gone = parts.get(3).is_some_and(|track| track.contains("gone"));
        if upstream.starts_with("refs/remotes/") && !gone {
            return Ok(Branch {
                shown: shown(upstream),
                full: upstream.to_owned(),
                caveat: None,
                unread,
                lost_head,
            });
        }
        let shown = shown(local);
        // git calls a damaged upstream gone too.
        let why = if gone {
            let upstream = self::shown(upstream);
            format!("{upstream}, the branch it tracks, is gone or damaged")
        } else {
            "it tracks no remote branch".to_owned()
        };
        return Ok(Branch {
            caveat: Some(format!(
                "scanned local {shown}, since {why}, so commits not yet pushed count as merged"
            )),
            shown,
            full: local.to_owned(),
            unread,
            lost_head,
        });
    }
    Err(no_branch(dir)?)
}

fn is_symref(dir: &Path, name: &str) -> Result<bool, CliError> {
    // git exits 1 for a ref that is no symref or not there, and 128 for one
    // whose target is damaged.
    let output = git_output(dir, &["symbolic-ref", "-q", name])?;
    Ok(output.status.code() != Some(1))
}

fn of_origin(said: &str) -> bool {
    said.contains("refs/remotes/origin/")
}

/// The error for a repo with no default branch to read, naming every branch
/// git cannot read.
fn no_branch(dir: &Path) -> Result<CliError, CliError> {
    let (readable, unread) = branches(dir)?;
    let mut message = "cannot tell this repo's default branch: it has no origin/HEAD and no main or master branch".to_owned();
    if !unread.is_empty() {
        let _ = write!(message, " git can read; git said: {}", unread.join("; "));
    }
    let error = CliError::new("no_branch", message);
    let remotes = git(dir, &["remote"])?;
    if !remotes.lines().any(|remote| remote == "origin") {
        return Ok(error);
    }
    Ok(if unread.is_empty() {
        // set-head fails on a branch never fetched.
        error.fix("git fetch origin && git remote set-head origin --auto")
    } else if !unread.iter().any(|said| of_origin(said)) && of_origin(&readable) {
        error.fix("git remote set-head origin --auto")
    } else if unread.iter().all(|said| of_origin(said)) {
        error.fix("delete the file of each damaged origin ref (git rev-parse --git-path REF prints its path), then git fetch origin && git remote set-head origin --auto")
    } else {
        // git fetches nothing while another branch is damaged, and deleting a
        // local one could lose commits not yet pushed.
        error
    })
}

/// Every branch's full ref, and git's warning of each it left out as damaged.
pub(crate) fn branches(dir: &Path) -> Result<(String, Vec<String>), CliError> {
    refs(dir, "--format=%(refname)", &["refs/heads", "refs/remotes"])
}

pub(crate) fn refs(
    dir: &Path,
    format: &str,
    asked: &[&str],
) -> Result<(String, Vec<String>), CliError> {
    let (refs, said) = git_said(dir, &[&["for-each-ref", format], asked].concat())?;
    // A warning that names no ref is about git's config.
    let unread = said.lines().filter(|line| line.contains("refs/"));
    Ok((refs, unread.map(printable).collect()))
}

fn words(line: &str) -> Vec<&str> {
    line.split(' ').collect()
}

/// Whether the clone at `dir` lacks some of its history.
pub(crate) fn shallow(dir: &Path) -> Result<bool, CliError> {
    Ok(git(dir, &["rev-parse", "--is-shallow-repository"])?.trim() == "true")
}

/// A full ref as people name it, such as `origin/main`.
pub(crate) fn shown(full: &str) -> String {
    let shown = ["refs/remotes/", "refs/heads/"]
        .iter()
        .find_map(|prefix| full.strip_prefix(prefix));
    shown.unwrap_or(full).to_owned()
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, CliError> {
    git_said(dir, args).map(|(printed, _)| printed)
}

/// What git printed, and what it said beside it, such as a ref it skipped.
fn git_said(dir: &Path, args: &[&str]) -> Result<(String, String), CliError> {
    let output = git_output(dir, args)?;
    if !output.status.success() {
        return Err(git_failed(args, &output));
    }
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok((text(&output.stdout), text(&output.stderr)))
}

/// The bytes git printed, by [`crate::git::output_from`].
pub(crate) fn git_from(dir: &Path, args: &[&str], input: &str) -> Result<Vec<u8>, CliError> {
    let output = crate::git::output_from(dir, args, input).map_err(|err| cannot_run(&err))?;
    if !output.status.success() {
        return Err(git_failed(args, &output));
    }
    Ok(output.stdout)
}

fn cannot_run(err: &std::io::Error) -> CliError {
    CliError::new("git_failed", format!("cannot run git: {err}"))
}

/// `git_failed` for the git `args` that ended as `output`, with what git said.
pub(crate) fn git_failed(args: &[&str], output: &std::process::Output) -> CliError {
    let said = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let said = if said.is_empty() {
        String::new()
    } else {
        format!(": {said}")
    };
    CliError::new(
        "git_failed",
        format!("git {} failed ({}){said}", args[0], output.status),
    )
}

/// [`crate::git::output`], as a `git_failed` error when git cannot run.
pub(crate) fn git_output(dir: &Path, args: &[&str]) -> Result<std::process::Output, CliError> {
    crate::git::output(dir, args).map_err(|err| cannot_run(&err))
}

/// The commits in `range` with a line that starts with one of `words`, such
/// as `closes|refs`, for [`commits`] to read, newest first.
pub(crate) fn log(dir: &Path, words: &str, range: &[&str]) -> Result<String, CliError> {
    let grep = format!("--grep=^[[:space:]]*({words}):?[[:space:]]");
    let mut args = vec![
        "log",
        "--no-show-signature",
        "--encoding=UTF-8",
        "--extended-regexp",
        "--regexp-ignore-case",
        &grep,
        // %B, not %s and %b: %s joins a first paragraph's lines.
        "--format=%H %ct%n%B%x00",
    ];
    args.extend(range);
    args.push("--");
    git(dir, &args)
}

pub(crate) struct Commit<'a> {
    pub(crate) id: &'a str,
    /// The committer time, in Unix seconds.
    pub(crate) at: i64,
    pub(crate) subject: &'a str,
    pub(crate) body: &'a str,
}

impl Commit<'_> {
    /// The pull request a squash merge's subject names, such as `(#55)`.
    pub(crate) fn pr(&self) -> Option<u64> {
        let rest = self.subject.trim_end().strip_suffix(')')?;
        rest.rsplit_once("(#")?.1.parse().ok()
    }
}

/// Each commit [`log`] printed, or a warning for a record without a commit
/// id and time.
pub(crate) fn commits(log: &str) -> impl Iterator<Item = Result<Commit<'_>, String>> {
    // git messages hold no NUL, so it ends each record.
    log.split('\0').filter_map(|record| {
        let mut lines = record.trim_start_matches('\n').splitn(3, '\n');
        let head = lines.next().filter(|head| !head.is_empty())?;
        let (id, at) = head.split_once(' ').unwrap_or((head, ""));
        let whole = matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit());
        let Some(at) = at.parse().ok().filter(|_| whole) else {
            let head = printable(head);
            return Some(Err(format!("skipped a commit git printed as {head}")));
        };
        Some(Ok(Commit {
            id,
            at,
            subject: lines.next().unwrap_or_default(),
            body: lines.next().unwrap_or_default(),
        }))
    })
}

/// What follows `word` or `word:` on `line`, when it starts so in any case.
fn after<'a>(word: &str, line: &'a str) -> Option<&'a str> {
    let (start, rest) = line.split_at_checked(word.len())?;
    let rest = rest.strip_prefix(':').unwrap_or(rest);
    (start.eq_ignore_ascii_case(word) && rest.starts_with(char::is_whitespace)).then_some(rest)
}

/// The Keys `line` names after `word`, as written, and what ended them early.
/// A line reads `Closes TM-1`, `Closes: TM-1.` or `Closes TM-1, TM-2`; one
/// whose first word is not a Key is prose.
pub(crate) fn keys<'a>(word: &str, line: &'a str) -> (Vec<&'a str>, Option<&'a str>) {
    let rest = after(word, line.trim()).unwrap_or_default();
    let mut keys = Vec::new();
    let words = rest.split(|c: char| c == ',' || c.is_whitespace());
    for word in words.filter(|word| !word.is_empty()) {
        let bare = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if tm_core::project::parse_issue_key(&bare.to_ascii_uppercase()).is_none() {
            return (keys, Some(word));
        }
        keys.push(bare);
    }
    (keys, None)
}

/// The Keys in the name of the branch at the full ref, as written; a remote's
/// own name is left out.
pub(crate) fn branch_keys(full: &str) -> Vec<String> {
    let remote = full.strip_prefix("refs/remotes/");
    let branch = remote.and_then(|rest| Some(rest.split_once('/')?.1));
    let branch = branch.unwrap_or(full);
    let mut keys = Vec::new();
    for part in branch.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        let words: Vec<&str> = part.split('-').collect();
        keys.extend(words.windows(2).map(|pair| pair.join("-")));
    }
    keys.retain(|key| tm_core::project::parse_issue_key(&key.to_ascii_uppercase()).is_some());
    keys
}

/// Each Key a `Closes` line in a commit body names, oldest commit first. Also
/// returns a warning for each line that goes on after its Keys, for each
/// Closes in a subject line, and for each record [`commits`] cannot read.
fn closings(log: &str) -> (Vec<Closing>, Vec<String>) {
    let mut seen = BTreeSet::new();
    let mut closings = Vec::new();
    let mut warnings = Vec::new();
    for commit in commits(log) {
        let commit = match commit {
            Ok(commit) => commit,
            Err(warning) => {
                warnings.push(warning);
                continue;
            }
        };
        let short = &commit.id[..7];
        if after("closes", commit.subject.trim()).is_some() {
            let unread = "a Closes in the subject is not read; put it in the body";
            warnings.push(format!("{short}: {unread}"));
        }
        for line in commit.body.lines() {
            let (keys, end) = keys("closes", line);
            if let Some(end) = end.filter(|_| !keys.is_empty()) {
                warnings.push(format!(
                    "{short}: read the Keys of \"{}\" up to {}, and ignored the rest",
                    printable(line.trim()),
                    printable(end)
                ));
            }
            for written in keys {
                // By the word as written: `tm-2` may be an import's id where
                // `TM-2` is a Key.
                if seen.insert((written, commit.id)) {
                    closings.push(Closing {
                        key: written.to_ascii_uppercase(),
                        written: written.to_owned(),
                        commit: commit.id.to_owned(),
                        at: commit.at,
                        pr: commit.pr(),
                    });
                }
            }
        }
    }
    (closings, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
    /// Keys in punctuation, an indented line, and one Key named twice.
    const TWICE: &str = "closes: tm-2, (TM-3);\n  Closes TM-1\nCloses TM-1\n";

    fn record(commit: &str, subject: &str, body: &str) -> String {
        format!("{commit} 1700000000\n{subject}\n{body}\0\n")
    }

    #[test]
    fn closes_lines_name_keys_in_commit_order() {
        let log = [
            record(A, "feat: one (#7)", "Body.\n\nCloses TM-1\nRefs TM-9\n"),
            record(B, "fix", TWICE),
            record(C, "chore", "Closes tm-u8g.4\nClosesx TM-5\nCloses\n"),
            record(C, "chore", "Closes the gap TM-6 left\nCloses `TM-4`:\n"),
            record(C, "chore", "Closes TM-7, see TM-8\n"),
            record(C, "Closes TM-10", ""),
            record("Good signature", "s", "Closes TM-9\n"),
        ]
        .concat();
        let closing = |key: &str, written: &str, commit: &str, pr| Closing {
            key: key.into(),
            written: written.into(),
            commit: commit.into(),
            at: 1_700_000_000,
            pr,
        };
        let (closings, warnings) = closings(&log);
        assert_eq!(
            closings,
            [
                closing("TM-1", "TM-1", A, Some(7)),
                closing("TM-2", "tm-2", B, None),
                closing("TM-3", "TM-3", B, None),
                closing("TM-1", "TM-1", B, None),
                closing("TM-4", "TM-4", C, None),
                closing("TM-7", "TM-7", C, None),
            ]
        );
        let line = "\"Closes TM-7, see TM-8\"";
        let ignored = format!("ccccccc: read the Keys of {line} up to see, and ignored the rest");
        assert_eq!(warnings[0], ignored);
        let subject = "ccccccc: a Closes in the subject is not read; put it in the body";
        assert_eq!(warnings[1], subject);
        assert!(warnings[2].starts_with("skipped a commit git printed as"));
        assert_eq!(warnings.len(), 3);
    }

    #[test]
    fn a_branchs_keys_are_whole_words_of_its_own_name() {
        for (full, keys) in [
            ("refs/heads/feat/tm-1-one", &["tm-1"][..]),
            ("refs/heads/b_long-tm-3-TM-1_x", &["tm-3", "TM-1"]),
            ("refs/remotes/tm-2/fix/tm-1", &["tm-1"]),
            ("refs/remotes/tm-2/HEAD", &[]),
            ("refs/heads/tm-1a", &[]),
            ("refs/heads/tm/1", &[]),
            ("refs/heads/atm-1", &["atm-1"]),
        ] {
            assert_eq!(branch_keys(full), keys, "{full}");
        }
    }

    #[test]
    fn a_commit_git_printed_without_a_time_is_skipped_with_a_warning() {
        for head in [A.to_owned(), format!("{A} soon")] {
            let (closings, warnings) = closings(&format!("{head}\nfix\nCloses TM-1\0\n"));
            assert_eq!(closings, [], "{head}");
            let skipped = format!("skipped a commit git printed as {head}");
            assert_eq!(warnings, [skipped]);
        }
    }

    #[test]
    fn a_commit_is_written_before_only_what_was_created_after_its_second() {
        assert!(written_before(10, 11_000));
        assert!(!written_before(10, 10_999));
        assert!(!written_before(10, 10_000));
    }
}
