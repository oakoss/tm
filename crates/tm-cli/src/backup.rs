//! The day's backup of a Workspace, and the collection of old ones (ADR 0015).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::ToSpan as _;
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::CliError;
use crate::export;
use crate::here::{self, Here};
use crate::output::{Output, printable};

/// `[backups]` in `config.toml` in tm's home.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Policy {
    /// Whether a write takes the day's backup.
    enabled: bool,
    keep_days: u32,
    keep_weeks: u32,
    keep_months: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            keep_days: 14,
            keep_weeks: 8,
            keep_months: 12,
        }
    }
}

impl Policy {
    /// What applies when the config cannot be read: back up, remove nothing.
    fn keep_all() -> Self {
        Self {
            enabled: true,
            keep_days: u32::MAX,
            keep_weeks: u32::MAX,
            keep_months: u32::MAX,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    backups: Policy,
}

/// The policy `home`'s `config.toml` sets, with the defaults where it sets
/// none; one that keeps every backup, with a warning, when it cannot be read.
fn policy(home: &Path) -> (Policy, Option<String>) {
    let path = home.join("config.toml");
    let read = match fs::read_to_string(&path) {
        Ok(text) => toml::from_str::<Config>(&text)
            .map(|config| config.backups)
            .map_err(|err| err.message().to_owned()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Policy::default()),
        Err(err) => Err(err.to_string()),
    };
    match read {
        Ok(policy) => (policy, None),
        Err(cause) => (
            Policy::keep_all(),
            Some(format!(
                "{}: {cause}; no old backup was removed",
                path.display()
            )),
        ),
    }
}

fn dir(home: &Path, workspace: Uuid) -> PathBuf {
    home.join("exports").join(workspace.to_string())
}

/// A file named as a dated export, or their directory when it could not be
/// read.
pub(crate) struct Listed {
    pub(crate) path: PathBuf,
    /// The id of each operation it holds, or why it reads as no backup.
    pub(crate) ops: Result<HashSet<Uuid>, String>,
}

/// Every backup of `workspace` in tm's `home`, newest first.
pub(crate) fn list(home: &Path, workspace: Uuid) -> Vec<Listed> {
    let dir = dir(home, workspace);
    let read = |named: Named| Listed {
        ops: operations(&named.path, workspace),
        path: named.path,
    };
    match named(&dir) {
        Ok(named) => named.into_iter().map(read).collect(),
        Err(err) => {
            let ops = Err(format!("could not be read: {err}"));
            vec![Listed { path: dir, ops }]
        }
    }
}

/// An entry of an exports directory named as a backup.
struct Named {
    date: Date,
    slot: Slot,
    path: PathBuf,
    /// Whether it is a regular file, as every backup tm writes is.
    file: bool,
}

/// In the order written: a day's own backup is newer than any it was kept
/// from replacing.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Kept(u32),
    Own,
}

/// What an exports directory holds named as backups, newest first. A link to
/// something missing, such as a disk not mounted, is an error, not none.
fn named(dir: &Path) -> io::Result<Vec<Named>> {
    let entries = match fs::read_dir(dir).and_then(Iterator::collect::<io::Result<Vec<_>>>) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let dangling = [dir.parent().unwrap_or(dir), dir]
                .into_iter()
                .find(|at| fs::symlink_metadata(at).is_ok() && fs::metadata(at).is_err());
            return match dangling {
                Some(link) => Err(io::Error::other(format!(
                    "{} links to something missing",
                    link.display()
                ))),
                None => Ok(Vec::new()),
            };
        }
        Err(err) => return Err(err),
    };
    let mut named: Vec<Named> = entries
        .iter()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let own = date_of(name).map(|date| (date, Slot::Own));
            let kept = || kept_of(name).map(|(date, n)| (date, Slot::Kept(n)));
            let (date, slot) = own.or_else(kept)?;
            Some(Named {
                date,
                slot,
                path: entry.path(),
                file: entry.file_type().is_ok_and(|kind| kind.is_file()),
            })
        })
        .collect();
    named.sort_by_key(|named| Reverse((named.date, named.slot)));
    Ok(named)
}

impl Named {
    /// Why this is no backup to rely on, when it is not: one dated later than
    /// today was left by a clock that ran ahead.
    fn passed_over(&self, today: Date) -> Option<&'static str> {
        if !self.file && self.date == today && self.slot == Slot::Own {
            Some(
                "is not a file tm wrote; move it away, since tm takes no daily backup while it is there",
            )
        } else if !self.file {
            Some("is not a file tm wrote, so it was passed over as a backup")
        } else if self.date > today && self.slot == Slot::Own {
            Some("is dated later than today, so it was passed over as a backup")
        } else {
            None
        }
    }
}

/// The newest dated export up to `today`.
fn current(named: &[Named], today: Date) -> Option<&Named> {
    (named.iter()).find(|named| named.slot == Slot::Own && named.passed_over(today).is_none())
}

/// A sound store's backups, before they are held against its log. Only the
/// newest is read, since each takes as long to read as the log does.
pub(crate) struct Backups {
    newest: Option<(Date, Listed)>,
    /// `None` when the directory could not be read.
    kept: Option<Vec<PathBuf>>,
    warnings: Vec<String>,
}

impl Backups {
    pub(crate) fn read(home: &Path, workspace: Uuid, today: Date) -> Self {
        let dir = dir(home, workspace);
        let named = match named(&dir) {
            Ok(named) => named,
            Err(err) => {
                let warning = format!("the backups could not be read: {}: {err}", dir.display());
                return Self {
                    newest: None,
                    kept: None,
                    warnings: vec![warning],
                };
            }
        };
        let newest = current(&named, today).map(|named| {
            let ops = operations(&named.path, workspace);
            let path = named.path.clone();
            (named.date, Listed { path, ops })
        });
        let passed_over = |named: &Named| {
            let why = named.passed_over(today)?;
            Some(format!("{} {why}", named.path.display()))
        };
        Self {
            newest,
            warnings: named.iter().filter_map(passed_over).collect(),
            kept: Some(
                (named.into_iter())
                    .filter(|named| named.slot != Slot::Own && named.file)
                    .map(|named| named.path)
                    .collect(),
            ),
        }
    }

    pub(crate) fn against(self, log: &HashSet<Uuid>) -> Standing {
        let mut warnings = self.warnings;
        let newest = self.newest.map(|(date, Listed { path, ops })| {
            let extra = ops.map(|ops| ops.difference(log).count());
            let shown = path.display();
            match &extra {
                Ok(0) => {}
                Ok(n) => {
                    let records = if *n == 1 { "record" } else { "records" };
                    warnings.push(format!(
                        "the newest backup, {shown}, holds {n} {records} the store does not: the store lost them, or an older backup was restored since; copy it somewhere safe before it is removed as old"
                    ));
                }
                // The export's collection may remove it.
                Err(why) => warnings.push(format!(
                    "the newest backup, {shown}, {}; move it somewhere safe in case it can be mended, then tm export --dated writes a fresh one",
                    printable(why)
                )),
            }
            Newest { date, path, extra }
        });
        Standing {
            newest,
            kept: self.kept,
            warnings,
        }
    }
}

/// How a sound store's backups stand to its log.
pub(crate) struct Standing {
    newest: Option<Newest>,
    /// `None` when the directory could not be read.
    kept: Option<Vec<PathBuf>>,
    pub(crate) warnings: Vec<String>,
}

struct Newest {
    date: Date,
    path: PathBuf,
    /// How many operations it holds that the log does not, or why it could
    /// not be read.
    extra: Result<usize, String>,
}

impl Standing {
    pub(crate) fn newest_json(&self) -> Value {
        self.newest.as_ref().map_or(Value::Null, |newest| {
            json!({
                "date": newest.date.to_string(),
                "path": newest.path.display().to_string(),
                "extra": newest.extra.as_ref().ok(),
                "unread": newest.extra.as_ref().err(),
            })
        })
    }

    pub(crate) fn kept_json(&self) -> Value {
        let shown = |path: &PathBuf| path.display().to_string();
        (self.kept.as_ref()).map_or(Value::Null, |kept| kept.iter().map(shown).collect())
    }

    pub(crate) fn write(&self, text: &mut String) {
        let kept = self.kept.as_deref();
        match (&self.newest, kept) {
            (Some(Newest { date, extra, .. }), _) => {
                let read = if extra.is_ok() {
                    "readable"
                } else {
                    "not usable"
                };
                let _ = writeln!(text, "newest backup: {date}, {read}");
            }
            (None, Some([])) if self.warnings.is_empty() => text.push_str("no backups\n"),
            (None, Some(_)) => text.push_str("no current backup\n"),
            (None, None) => {}
        }
        let kept = kept.unwrap_or_default();
        if !kept.is_empty() {
            text.push_str(
                "backups kept from being replaced, which stay until a person deletes them:\n",
            );
        }
        for path in kept {
            let _ = writeln!(text, "  {}", path.display());
        }
    }
}

fn operations(path: &Path, workspace: Uuid) -> Result<HashSet<Uuid>, String> {
    let unread = |err: io::Error| format!("could not be read: {err}");
    // Reading a pipe would wait for ever.
    if !fs::metadata(path).map_err(unread)?.is_file() {
        return Err("is not a file tm wrote".to_owned());
    }
    ids(&fs::read(path).map_err(unread)?, workspace)
}

fn ids(mut export: &[u8], workspace: Uuid) -> Result<HashSet<Uuid>, String> {
    let (of, ops) = tm_store::read_export_ids(&mut export)
        .map_err(|err| format!("cannot be restored: {err}"))?;
    if of == workspace {
        Ok(ops)
    } else {
        Err(format!("holds another Workspace, {of}"))
    }
}

/// The backup for `date` in an exports directory.
fn file(dir: &Path, date: Date) -> PathBuf {
    dir.join(format!("{date}.jsonl"))
}

/// The name every staging directory starts with.
const PREFIX: &str = ".tm-import-";

/// How long a write waits for another process's export: past the 0.9 s an
/// export takes at 10,000 Issues, short of a hang.
const WAIT: Duration = Duration::from_secs(5);

/// A Workspace's exports directory, locked while this is held, so one export
/// or collection runs in it at a time.
struct Exports {
    dir: PathBuf,
    _lock: fs::File,
}

impl Exports {
    fn lock(home: &Path, workspace: Uuid) -> Result<Self, CliError> {
        let (dir, path, lock) = Self::open(home, workspace)?;
        lock.lock().map_err(|err| CliError::io(&path, &err))?;
        Ok(Self { dir, _lock: lock })
    }

    /// The lock, waiting at most `wait`; none if another process still holds
    /// it then.
    fn try_lock(home: &Path, workspace: Uuid, wait: Duration) -> Result<Option<Self>, CliError> {
        let (dir, path, lock) = Self::open(home, workspace)?;
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(Some(Self { dir, _lock: lock })),
                Err(fs::TryLockError::WouldBlock) if started.elapsed() < wait => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(fs::TryLockError::WouldBlock) => return Ok(None),
                Err(fs::TryLockError::Error(err)) => return Err(CliError::io(&path, &err)),
            }
        }
    }

    fn open(home: &Path, workspace: Uuid) -> Result<(PathBuf, PathBuf, fs::File), CliError> {
        let dir = dir(home, workspace);
        fs::create_dir_all(&dir).map_err(|err| CliError::io(&dir, &err))?;
        let path = dir.join(".lock");
        let lock = fs::File::create(&path).map_err(|err| CliError::io(&path, &err))?;
        Ok((dir, path, lock))
    }

    fn file(&self, date: Date) -> PathBuf {
        file(&self.dir, date)
    }

    /// Moves the backup of `date` aside when `export`, about to replace it,
    /// lacks operations it holds, or it cannot be read to tell; the warning.
    ///
    /// # Errors
    ///
    /// `io` when it cannot be looked up or moved, so it is not replaced.
    fn keep_fuller(
        &self,
        date: Date,
        export: &[u8],
        workspace: Uuid,
    ) -> Result<Option<String>, CliError> {
        let target = self.file(date);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {}
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(CliError::io(&target, &err));
            }
            _ => return Ok(None),
        }
        let new = ids(export, workspace).map_err(|why| CliError::new("io", why))?;
        let why = match operations(&target, workspace) {
            Ok(old) => match old.difference(&new).count() {
                0 => return Ok(None),
                1 => "holds 1 record the log no longer does".to_owned(),
                n => format!("holds {n} records the log no longer does"),
            },
            Err(why) => printable(&why),
        };
        // Past the highest there, since `list` takes a higher one for newer.
        let named = named(&self.dir).map_err(|err| CliError::io(&self.dir, &err))?;
        let highest = (named.iter()).find_map(|named| match named.slot {
            Slot::Kept(n) if named.date == date => Some(n),
            _ => None,
        });
        let kept = self.dir.join(kept_name(date, highest.unwrap_or(0) + 1));
        fs::rename(&target, &kept).map_err(|err| {
            let message = format!(
                "{} could not be kept as {}, so it was not replaced: {err}",
                target.display(),
                kept.display()
            );
            CliError::new("io", message).with("path", target.display().to_string())
        })?;
        Ok(Some(format!(
            "today's earlier backup {why}; it was kept as {}",
            kept.display()
        )))
    }

    /// Removes staging directories an export left when it was killed, since
    /// any still writing holds the lock, and the backups `policy` does not
    /// keep; a warning for each that could not be removed. Nothing is removed
    /// through a symbolic link, which may lead out of tm's home.
    fn collect(&self, today: Date, policy: &Policy) -> Vec<String> {
        if let Some(dir) = linked(&self.dir) {
            return vec![format!(
                "old backups were not removed: {} is a symbolic link, and tm removes nothing through one",
                dir.display()
            )];
        }
        let failed = |path: &Path, err: &io::Error| {
            format!("old backups were not removed: {}: {err}", path.display())
        };
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) => return vec![failed(&self.dir, &err)],
        };
        let mut warnings = Vec::new();
        let mut backups = Vec::new();
        for entry in entries {
            let entry = match entry.and_then(|entry| Ok((entry.file_type()?, entry))) {
                Ok(entry) => entry,
                Err(err) => {
                    warnings.push(failed(&self.dir, &err));
                    continue;
                }
            };
            let (kind, entry) = entry;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if kind.is_dir() && name.starts_with(PREFIX) {
                if let Err(err) = fs::remove_dir_all(entry.path()) {
                    warnings.push(format!(
                        "old staging was not removed: {}: {err}",
                        entry.path().display()
                    ));
                }
            } else if let Some(date) = kind.is_file().then(|| date_of(name)).flatten() {
                backups.push((date, entry.path()));
            }
        }
        let dates: Vec<Date> = backups.iter().map(|(date, _)| *date).collect();
        let kept = keep(&dates, today, policy);
        for (date, path) in backups {
            if !kept.contains(&date)
                && let Err(err) = fs::remove_file(&path)
            {
                warnings.push(failed(&path, &err));
            }
        }
        warnings
    }
}

/// The exports directory, or `dir` in it, when either is a symbolic link.
fn linked(dir: &Path) -> Option<&Path> {
    let parent = dir.parent().unwrap_or(dir);
    [parent, dir]
        .into_iter()
        .find(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()))
}

/// The date of a backup by its file name, for the names tm writes only.
fn date_of(name: &str) -> Option<Date> {
    let stem = name.strip_suffix(".jsonl")?;
    let date = Date::strptime("%Y-%m-%d", stem).ok()?;
    (date.to_string() == stem).then_some(date)
}

/// The name of the `n`th backup of `date` kept from being replaced, which
/// [`date_of`] refuses, so collection never removes one.
fn kept_name(date: Date, n: u32) -> String {
    match n {
        1 => format!("{date}-kept.jsonl"),
        n => format!("{date}-kept-{n}.jsonl"),
    }
}

fn kept_of(name: &str) -> Option<(Date, u32)> {
    let (date, rest) = name.strip_suffix(".jsonl")?.split_once("-kept")?;
    let date = date_of(&format!("{date}.jsonl"))?;
    let n = rest.strip_prefix('-').map_or(Some(1), |n| n.parse().ok())?;
    (kept_name(date, n) == name).then_some((date, n))
}

/// The dates `policy` keeps of `dates`: each in the last `keep_days` days,
/// the newest of each of the last `keep_weeks` ISO weeks and of each of the
/// last `keep_months` months, the newest up to `today`, and each after it,
/// from a clock that ran ahead.
fn keep(dates: &[Date], today: Date, policy: &Policy) -> BTreeSet<Date> {
    let limit = |count: u32| i32::try_from(count).unwrap_or(i32::MAX);
    let (keep_days, keep_weeks, keep_months) = (
        limit(policy.keep_days),
        limit(policy.keep_weeks),
        limit(policy.keep_months),
    );
    let monday = |date: Date| date - i64::from(date.weekday().to_monday_zero_offset()).days();
    let month = |date: Date| i32::from(date.year()) * 12 + i32::from(date.month());
    let (past, future): (Vec<Date>, Vec<Date>) = dates.iter().partition(|&&date| date <= today);
    let mut kept: BTreeSet<Date> = future.into_iter().collect();
    let mut weeks = BTreeMap::new();
    let mut months = BTreeMap::new();
    for &date in &past {
        if (today - date).get_days() < keep_days {
            kept.insert(date);
        }
        let week = monday(date);
        if (monday(today) - week).get_days() / 7 < keep_weeks {
            let newest = weeks.entry(week).or_insert(date);
            *newest = (*newest).max(date);
        }
        if month(today) - month(date) < keep_months {
            let newest = months.entry(month(date)).or_insert(date);
            *newest = (*newest).max(date);
        }
    }
    kept.extend(weeks.into_values());
    kept.extend(months.into_values());
    kept.extend(past.iter().max());
    kept
}

/// Takes `today`'s backup of `here`'s Workspace when it has none, then
/// collects old ones; the warnings of what failed. Run after a write that
/// added to the log, so the log always differs from the last backup's.
pub(crate) fn daily(here: &Here, today: Date) -> Vec<String> {
    if held(&file(&dir(&here.home, here.workspace.id), today)) == Held::Backup {
        return Vec::new();
    }
    let (policy, unread) = policy(&here.home);
    if !policy.enabled {
        return clear_staging(here, today);
    }
    let mut warnings = match back_up(here, today) {
        Ok(Some(exports)) => exports.collect(today, &policy),
        Ok(None) => Vec::new(),
        Err(err) => {
            let fix = err.fix.map_or_else(String::new, |fix| format!("; {fix}"));
            vec![format!(
                "today's backup was not written: {}{fix}",
                err.message
            )]
        }
    };
    warnings.extend(unread);
    warnings
}

/// With backups off and no backup today, removes the staging directories a
/// killed export left, taking the lock only when there are some and no
/// export holds it, since one that does collects them itself.
fn clear_staging(here: &Here, today: Date) -> Vec<String> {
    let dir = dir(&here.home, here.workspace.id);
    let not_removed = |cause: &str| vec![format!("old staging was not removed: {cause}")];
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => return not_removed(&format!("{}: {err}", dir.display())),
    };
    // An entry that cannot be read may be one; collect reports it.
    let staging = |entry: io::Result<fs::DirEntry>| match entry {
        Ok(entry) => {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && entry.file_name().to_string_lossy().starts_with(PREFIX)
        }
        Err(_) => true,
    };
    if linked(&dir).is_some() || !entries.into_iter().any(staging) {
        return Vec::new();
    }
    match Exports::try_lock(&here.home, here.workspace.id, Duration::ZERO) {
        Ok(Some(exports)) => exports.collect(today, &Policy::keep_all()),
        Ok(None) => Vec::new(),
        Err(err) => not_removed(&err.message),
    }
}

/// Writes the export to tm's home as `exports/<Workspace>/<local date>.jsonl`,
/// replacing that day's, unless it matches the newest one there, then
/// collects old ones. One holding more than the export is kept beside it.
pub(crate) fn dated() -> Result<Output, CliError> {
    let here = here::open()?;
    let opened = here.warnings.clone();
    dated_in(here).map_err(|err| err.warned(opened))
}

fn dated_in(here: Here) -> Result<Output, CliError> {
    // Held from before the log is read until the rename, so an export that
    // read an older log cannot land after a newer one.
    let exports = Exports::lock(&here.home, here.workspace.id)?;
    let checked = export::stage(&here, &exports.dir)?;
    let today = jiff::ZonedDateTime::now().date();
    let target = exports.file(today);
    let named = named(&exports.dir).map_err(|err| CliError::io(&exports.dir, &err))?;
    let newest = current(&named, today).map(|named| named.path.clone());
    let ops = checked.ops();
    let mut warnings = Vec::new();
    let held = match newest.as_ref().map(|newest| (newest, fs::read(newest))) {
        Some((_, Ok(held))) => Some(held),
        Some((_, Err(err))) if err.kind() == io::ErrorKind::NotFound => None,
        // `keep_fuller` warns of today's.
        Some((newest, Err(_))) if *newest == target => None,
        Some((newest, Err(err))) => {
            warnings.push(format!(
                "{}: {err}; wrote a new export rather than compare with it",
                newest.display()
            ));
            None
        }
        None => None,
    };
    // Kept only while it would still restore, header included.
    let unchanged = held.is_some_and(|held| {
        tm_store::read_export(&mut held.as_slice()).ok() == Some((here.workspace.id, ops))
            && after_header(&held) == after_header(checked.bytes())
    });
    let file = if let (true, Some(newest)) = (unchanged, newest) {
        newest
    } else {
        warnings.extend(exports.keep_fuller(today, checked.bytes(), here.workspace.id)?);
        if let Err(err) = checked.persist(&target) {
            return Err(err.warned(warnings));
        }
        target
    };
    let text = if unchanged {
        format!("Nothing changed since {}; wrote nothing\n", file.display())
    } else {
        format!("Wrote {} ({ops} operations)\n", file.display())
    };
    let mut output = Output::new(
        text,
        json!({ "file": file.display().to_string(), "ops": ops, "written": !unchanged }),
    );
    let (policy, unread) = policy(&here.home);
    warnings.extend(exports.collect(today, &policy));
    warnings.extend(unread);
    output.warnings = here.warnings;
    output.warnings.extend(warnings);
    Ok(output)
}

/// An export without its header line, which carries the time it was made.
fn after_header(export: &[u8]) -> &[u8] {
    export
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(&[][..], |end| &export[end + 1..])
}

#[derive(Debug, PartialEq, Eq)]
enum Held {
    Backup,
    /// Nothing, or an empty file, which a backup replaces.
    Missing,
    /// Something tm did not write there, which it leaves alone.
    Other,
}

fn held(path: &Path) -> Held {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => Held::Backup,
        Ok(meta) if meta.is_file() => Held::Missing,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Held::Missing,
        Ok(_) | Err(_) => Held::Other,
    }
}

/// Writes today's backup unless another process wrote it first, and returns
/// the still-locked directory for collection. A holder that keeps the lock
/// past [`WAIT`] is an error, since it may write no backup.
fn back_up(here: &Here, today: Date) -> Result<Option<Exports>, CliError> {
    let Some(exports) = Exports::try_lock(&here.home, here.workspace.id, WAIT)? else {
        return Err(CliError::new(
            "io",
            format!(
                "another tm process held {} for {} s; a later write tries again",
                dir(&here.home, here.workspace.id).join(".lock").display(),
                WAIT.as_secs()
            ),
        ));
    };
    let file = exports.file(today);
    match held(&file) {
        Held::Backup => return Ok(None),
        Held::Missing => {}
        Held::Other => {
            return Err(CliError::new(
                "io",
                format!(
                    "{} is not a file tm wrote, so it was left alone and old backups were not removed",
                    file.display()
                ),
            ));
        }
    }
    export::stage(here, &exports.dir)?.persist(&file)?;
    Ok(Some(exports))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> Date {
        text.parse().unwrap()
    }

    #[test]
    fn collection_keeps_each_tier_of_daily_backups() {
        let today = date("2026-10-22");
        // Oldest first, so the newest of a week or month is not the first seen.
        let dates: Vec<Date> = (0..400).rev().map(|days| today - days.days()).collect();
        let kept = keep(&dates, today, &Policy::default());
        let mut expected: BTreeSet<Date> = (0..14).map(|days| today - days.days()).collect();
        for newest in [
            // Sundays, ending the last 8 ISO weeks.
            "2026-10-04",
            "2026-09-27",
            "2026-09-20",
            "2026-09-13",
            "2026-09-06",
            // Month ends, for the last 12 months.
            "2026-09-30",
            "2026-08-31",
            "2026-07-31",
            "2026-06-30",
            "2026-05-31",
            "2026-04-30",
            "2026-03-31",
            "2026-02-28",
            "2026-01-31",
            "2025-12-31",
            "2025-11-30",
        ] {
            expected.insert(date(newest));
        }
        assert_eq!(kept, expected);
    }

    #[test]
    fn collection_keeps_the_newest_of_a_week_or_month_however_sparse() {
        let today = date("2026-10-22");
        let policy = Policy {
            keep_days: 0,
            ..Policy::default()
        };
        let dates = [
            date("2026-10-20"),
            date("2026-10-19"),
            date("2026-10-02"),
            date("2026-10-01"),
        ];
        let kept = keep(&dates, today, &policy);
        let expected = [date("2026-10-20"), date("2026-10-02")];
        assert_eq!(kept, BTreeSet::from(expected));
    }

    #[test]
    fn collection_always_keeps_the_newest_backup_and_any_dated_later() {
        let none = Policy {
            enabled: true,
            keep_days: 0,
            keep_weeks: 0,
            keep_months: 0,
        };
        let dates = [date("2019-03-01"), date("2020-01-01"), date("2999-01-01")];
        let kept = keep(&dates, date("2026-10-22"), &none);
        assert_eq!(
            kept,
            BTreeSet::from([date("2020-01-01"), date("2999-01-01")])
        );
    }

    #[test]
    fn a_policy_that_could_not_be_read_keeps_every_backup() {
        let today = date("2026-10-22");
        // Old days in one week and one month, which a tier alone would thin.
        let dates: Vec<Date> = (100..130).map(|days| today - days.days()).collect();
        let kept = keep(&dates, today, &Policy::keep_all());
        assert_eq!(kept, dates.into_iter().collect());
    }

    #[test]
    fn only_tm_backup_names_have_a_date() {
        assert_eq!(date_of("2026-10-22.jsonl"), Some(date("2026-10-22")));
        for name in [
            "2026-10-22.json",
            "2026-10-22.jsonl.bak",
            "2026-1-2.jsonl",
            "notes.jsonl",
            "2026-13-01.jsonl",
        ] {
            assert_eq!(date_of(name), None, "{name}");
        }
        for n in [1, 2, 10] {
            let day = date("2026-10-22");
            let name = kept_name(day, n);
            assert_eq!(kept_of(&name), Some((day, n)), "{name}");
            assert_eq!(date_of(&name), None, "{name}");
        }
        for name in [
            "2026-10-22.jsonl",
            "2026-10-22-keptsake.jsonl",
            "2026-10-22-kept-1.jsonl",
            "2026-10-22-kept-02.jsonl",
            "2026-10-22-kept-.jsonl",
            "notes-kept.jsonl",
        ] {
            assert_eq!(kept_of(name), None, "{name}");
        }
    }

    #[test]
    fn a_config_sets_what_it_names_and_refuses_unknown_keys() {
        let root = std::env::temp_dir().join(format!("tm-policy-{}", Uuid::now_v7()));
        fs::create_dir_all(&root).unwrap();
        let missing = policy(&root);
        fs::write(root.join("config.toml"), "[backups]\nkeep_days = 3\n").unwrap();
        let partial = policy(&root);
        fs::write(root.join("config.toml"), "[backups]\nkeep_day = 3\n").unwrap();
        let key = policy(&root);
        fs::write(root.join("config.toml"), "[backup]\nenabled = false\n").unwrap();
        let table = policy(&root);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(missing, (Policy::default(), None));
        assert_eq!(
            partial,
            (
                Policy {
                    keep_days: 3,
                    ..Policy::default()
                },
                None
            )
        );
        for (refused, named) in [(key, "keep_day"), (table, "backup")] {
            assert_eq!(refused.0, Policy::keep_all());
            assert!(refused.1.is_some_and(|warning| warning.contains(named)));
        }
    }

    #[test]
    fn only_a_nonempty_file_counts_as_the_days_backup() {
        let root = std::env::temp_dir().join(format!("tm-held-{}", Uuid::now_v7()));
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("full"), "{}\n").unwrap();
        fs::write(root.join("empty"), "").unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("dangling")).unwrap();
        std::os::unix::fs::symlink(root.join("full"), root.join("link")).unwrap();
        let found: Vec<Held> = ["full", "empty", "missing", "dir", "dangling", "link"]
            .iter()
            .map(|name| held(&root.join(name)))
            .collect();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            found,
            [
                Held::Backup,
                Held::Missing,
                Held::Missing,
                Held::Other,
                Held::Other,
                Held::Other
            ]
        );
    }
}
