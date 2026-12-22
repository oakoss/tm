//! Files `tm init` writes for a repo to share: checked to be ones git can
//! give a clone, written together, and removed together when one fails.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::error::CliError;
use crate::init::refused;

/// A file the repo at some root does not have yet.
pub(crate) struct NewFile {
    /// Its path from the root, with `/` between parts, as git prints it.
    pub(crate) name: String,
    pub(crate) text: String,
}

/// Each name of `files`, as a sentence gives them.
pub(crate) fn names(files: &[NewFile]) -> String {
    let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    names.join(" and ")
}

/// Refuses unless a file `name` written under `root` would reach a clone.
pub(crate) fn check_shareable(root: &Path, name: &str) -> Result<(), String> {
    for dir in parents(name) {
        check_dir(&root.join(dir), name)?;
    }
    check_not_ignored(root, name)
}

/// The directories `name` goes in, outermost first.
fn parents(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('/').map(|(at, _)| &name[..at])
}

/// Removes something [`write`] made.
type Remove = fn(&Path) -> io::Result<()>;

/// Writes each of `files` with the directories it needs once all are
/// [`check_shareable`], checks git shares it, then runs `last`, for a change
/// to a file that stays the owner's. A failure of any of them removes what
/// this call made.
pub(crate) fn write(
    root: &Path,
    files: &[NewFile],
    last: impl FnOnce() -> Result<(), CliError>,
) -> Result<(), CliError> {
    (files.iter())
        .try_for_each(|file| check_shareable(root, &file.name))
        .map_err(refused)?;
    let mut made: Vec<(PathBuf, Remove)> = Vec::new();
    let written = files.iter().try_for_each(|file| {
        for dir in parents(&file.name) {
            let dir = root.join(dir);
            match fs::create_dir(&dir) {
                Ok(()) => made.push((dir, |dir| fs::remove_dir(dir))),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(io_failed(&dir, failed(&dir, &err))),
            }
        }
        let target = root.join(&file.name);
        write_new(&target, &file.text)?;
        made.push((target, |file| fs::remove_file(file)));
        check_git_sees(root, &file.name).map_err(refused)
    });
    written.and_then(|()| last()).map_err(|err| {
        (made.iter().rev()).fold(err, |err, (path, remove)| undone(err, path, remove(path)))
    })
}

pub(crate) fn io_failed(path: &Path, message: String) -> CliError {
    CliError::new("io", message).with("path", path.display().to_string())
}

/// Names a path a failed `init` could not clean up, for the caller to remove.
pub(crate) fn left_behind(err: CliError, path: &Path) -> CliError {
    let mut paths = match err.details.get("left_behind") {
        Some(serde_json::Value::Array(paths)) => paths.clone(),
        _ => Vec::new(),
    };
    paths.push(json!(path.display().to_string()));
    err.with("left_behind", paths)
}

/// `err` naming `path` when `removed`, the attempt to remove it, failed. A
/// directory holding something else is not this run's to remove.
fn undone(mut err: CliError, path: &Path, removed: io::Result<()>) -> CliError {
    use io::ErrorKind::{DirectoryNotEmpty, NotFound};
    match removed {
        Err(why) if !matches!(why.kind(), NotFound | DirectoryNotEmpty) => {
            let _ = write!(
                err.message,
                "; {} was left behind ({why}), so remove it",
                path.display()
            );
            left_behind(err, path)
        }
        _ => err,
    }
}

/// `dir`, which `file` goes in, must be a real directory named exactly that,
/// or absent: git does not track a file reached through a symlink, and
/// records `.Config` as a different path than the `.config` a case-sensitive
/// clone looks for.
fn check_dir(dir: &Path, file: &str) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(dir) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(failed(dir, &err)),
    };
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) {
        let exact = fs::read_dir(parent)
            .map_err(|err| failed(parent, &err))?
            .filter_map(Result::ok)
            .any(|entry| entry.file_name() == name);
        if !exact {
            return Err(format!(
                "{} holds a {} spelled in another case; tm init writes {file}, and git tells the two apart",
                parent.display(),
                name.display()
            ));
        }
    }
    if metadata.is_symlink() {
        return Err(format!(
            "{} is a symlink; tm init writes {file} only into a real directory git can track",
            dir.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!(
            "{} is not a directory; tm init writes {file}",
            dir.display()
        ));
    }
    Ok(())
}

/// Refuses when git would ignore `file`, since no clone would get it.
fn check_not_ignored(root: &Path, file: &str) -> Result<(), String> {
    // Without --verbose, `git check-ignore` exits 0 only when the path ends up
    // ignored; with it, a `!` rule that lets the file through also matches.
    let ignored = git(root, &["check-ignore", "--quiet", "--", file])?;
    match ignored.status.code() {
        Some(1) => Ok(()),
        Some(0) => {
            let rule = git(root, &["check-ignore", "--verbose", "--", file])?;
            Err(format!(
                "git ignores {file} ({}), so no clone would see it; change that rule first",
                String::from_utf8_lossy(&rule.stdout).trim()
            ))
        }
        _ => Err(git_failed("check-ignore", &ignored)),
    }
}

/// Confirms git shares `relative`, a path from the repo root: it is a file
/// of this repo under its exact name, new or tracked before, and the index
/// holds no other spelling of it. A nested repo, an ignore rule, or a
/// case-insensitive match on disk or in the index would each keep it from
/// a clone.
pub(crate) fn check_git_sees(root: &Path, relative: &str) -> Result<(), String> {
    let listed = |pathspec: &str, others: bool| -> Result<Vec<String>, String> {
        let mut args = vec!["ls-files", "--cached", "-z"];
        if others {
            args.extend(["--others", "--exclude-standard"]);
        }
        args.extend(["--", pathspec]);
        let output = git(root, &args)?;
        if !output.status.success() {
            return Err(git_failed("ls-files", &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect())
    };
    let seen = listed(relative, true)?;
    if seen != [relative] {
        return Err(format!(
            "git does not see {relative} as a file of this repo (it lists: {}), so no clone would get it",
            if seen.is_empty() {
                "nothing".into()
            } else {
                seen.join(", ")
            }
        ));
    }
    let spellings = listed(&format!(":(icase){relative}"), false)?;
    if let Some(other) = spellings.iter().find(|entry| *entry != relative) {
        return Err(format!(
            "git tracks {other}, which this disk does not tell apart from {relative}; a clone would look for {relative}, so rename or remove {other} first"
        ));
    }
    Ok(())
}

/// Whether `file` is in the repo at `root` but not yet in git, and not
/// ignored.
pub(crate) fn untracked(root: &Path, file: &str) -> bool {
    let args = ["ls-files", "--others", "--exclude-standard", "--", file];
    git(root, &args).is_ok_and(|output| output.status.success() && !output.stdout.is_empty())
}

fn git(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    crate::git::output(root, args).map_err(|err| format!("cannot run git {}: {err}", args[0]))
}

fn git_failed(command: &str, output: &std::process::Output) -> String {
    format!(
        "git {command} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

pub(crate) fn failed(path: &Path, err: &io::Error) -> String {
    format!("{}: {err}", path.display())
}

/// Writes `text` to a file that must not exist yet, so a concurrent
/// `tm init` fails rather than overwriting. A file this call created but
/// could not finish is removed, so a retry is not blocked by it.
fn write_new(target: &Path, text: &str) -> Result<(), CliError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|err| io_failed(target, failed(target, &err)))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|err| match fs::remove_file(target) {
            Ok(()) => io_failed(target, failed(target, &err)),
            Err(cleanup) => left_behind(
                io_failed(
                    target,
                    format!(
                        "{}; the partial file was left behind ({cleanup}), so remove it",
                        failed(target, &err)
                    ),
                ),
                target,
            ),
        })
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use super::*;

    #[test]
    fn only_what_this_run_could_not_remove_is_named() {
        let after = |removed| undone(refused("no".into()), Path::new("/r/tm"), removed);
        for quiet in [
            Ok(()),
            Err(Error::from(ErrorKind::NotFound)),
            Err(Error::from(ErrorKind::DirectoryNotEmpty)),
        ] {
            let err = after(quiet);
            assert_eq!(err.message, "no");
            assert!(!err.details.contains_key("left_behind"));
        }
        let err = after(Err(Error::from(ErrorKind::PermissionDenied)));
        assert_eq!(
            err.message,
            "no; /r/tm was left behind (permission denied), so remove it"
        );
        assert_eq!(err.details["left_behind"], serde_json::json!(["/r/tm"]));
    }
}
