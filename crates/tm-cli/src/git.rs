//! The git processes tm starts.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// What `git args` printed in `dir`, however it exited. It takes no
/// optional locks, so it never holds up another git. git's trace variables
/// are left out, so stderr carries only what git has to say, and so are those
/// that change what a path in `args` means.
pub(crate) fn output(dir: &Path, args: &[&str]) -> io::Result<Output> {
    let _git = tracing::debug_span!("git", ?args).entered();
    command(dir, args).output()
}

/// [`output`], with `input` on git's stdin, and fetching nothing that a partial
/// clone left out.
pub(crate) fn output_from(dir: &Path, args: &[&str], input: &str) -> io::Result<Output> {
    let _git = tracing::debug_span!("git", ?args).entered();
    let mut command = command(dir, args);
    command.env("GIT_NO_LAZY_FETCH", "1");
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    std::thread::scope(|scope| {
        // Written beside the reading, or both pipes could fill. A git that
        // stops reading says why in its status.
        scope.spawn(move || stdin.map(|mut stdin| stdin.write_all(input.as_bytes())));
        child.wait_with_output()
    })
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0");
    for (name, _) in std::env::vars_os() {
        let named = name.to_string_lossy();
        if named.starts_with("GIT_TRACE") || named.ends_with("_PATHSPECS") {
            command.env_remove(name);
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn git_is_read_while_it_is_still_being_written_to() {
        let dir = std::env::temp_dir().join(format!("tm-git-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(output(&dir, &["init", "--quiet"]).unwrap().status.success());
        // More than the pipes hold, each way.
        let ids = format!("{}\n", "1".repeat(40)).repeat(20_000);
        let (done, answer) = mpsc::channel();
        let at = dir.clone();
        std::thread::spawn(move || done.send(output_from(&at, &["cat-file", "--batch"], &ids)));
        let printed = answer.recv_timeout(Duration::from_secs(60));
        let printed = printed.expect("git and tm wait for each other").unwrap();
        let lines = printed.stdout.split(|byte| *byte == b'\n');
        assert_eq!(
            lines.filter(|line| line.ends_with(b" missing")).count(),
            20_000
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
