//! `--watch` prints a list command's result again when another process
//! writes (ADR 0018).

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tm_core::Actor;

use crate::support::{Scratch, initialized, jace, tm};

/// Long enough for several polls on a loaded runner.
const WAIT: Duration = Duration::from_secs(10);

/// A `tm` watching, killed when dropped so a failed test leaves none behind.
struct Watching {
    child: Child,
    lines: Option<Receiver<String>>,
}

impl Watching {
    fn start(scratch: &Scratch, repo: &Path, args: &[&str]) -> Self {
        Self::start_with(scratch, repo, args, &[])
    }

    fn start_with(scratch: &Scratch, repo: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut child = jace(scratch, repo, args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines: Some(lines),
        }
    }

    fn next(&self) -> String {
        self.lines.as_ref().unwrap().recv_timeout(WAIT).unwrap()
    }

    fn quiet_for(&self, time: Duration) -> bool {
        self.lines.as_ref().unwrap().recv_timeout(time).is_err()
    }

    /// Stops reading, so the pipe closes once the reader thread next wakes.
    fn close(&mut self) {
        self.lines = None;
    }

    fn exited(&mut self) -> ExitStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "still watching");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn keys(line: &str) -> Vec<String> {
    let doc: Value = serde_json::from_str(line).unwrap_or_else(|err| panic!("{err}: {line}"));
    doc["data"]["issues"]
        .as_array()
        .unwrap_or_else(|| panic!("{line}"))
        .iter()
        .map(|issue| issue["key"].as_str().unwrap().to_owned())
        .collect()
}

/// A write from another process.
fn create(scratch: &Scratch, repo: &Path, title: &str) {
    let made = tm(
        scratch,
        repo,
        &["create", "--type", "task", "--title", title],
    );
    assert!(made.status.success(), "{made:?}");
}

fn store_path(scratch: &Scratch) -> PathBuf {
    let mut workspaces = fs::read_dir(scratch.home().join("workspaces")).unwrap();
    workspaces.next().unwrap().unwrap().path().join("store.db")
}

#[test]
fn a_write_elsewhere_prints_the_list_again_as_one_document_a_line() {
    let scratch = Scratch::new();
    let (repo, _store, _project) = initialized(&scratch);
    create(&scratch, &repo, "a");
    let watching = Watching::start(&scratch, &repo, &["--json", "list", "--watch"]);
    assert_eq!(keys(&watching.next()), ["TM-1"]);
    assert!(
        watching.quiet_for(Duration::from_secs(1)),
        "no write, no list"
    );
    create(&scratch, &repo, "b");
    assert_eq!(keys(&watching.next()).len(), 2);
}

#[test]
fn a_watch_leaves_a_scheme_change_for_a_command_someone_reads() {
    let scratch = Scratch::new();
    let (repo, _store, _project) = initialized(&scratch);
    create(&scratch, &repo, "a");
    let scheme = store_path(&scratch).with_file_name("scheme.toml");
    fs::write(&scheme, "[fields.area]\ntype = \"number\"\n").unwrap();
    let watching = Watching::start(&scratch, &repo, &["--json", "list", "--watch"]);
    assert_eq!(keys(&watching.next()), ["TM-1"]);
    drop(watching);
    let listed = tm(&scratch, &repo, &["list"]);
    assert!(
        String::from_utf8_lossy(&listed.stderr)
            .contains("the Scheme changed since tm last read it here"),
        "{listed:?}"
    );
}

#[test]
fn a_startup_warning_comes_in_the_first_document_only() {
    let scratch = Scratch::new();
    let (repo, _store, _project) = initialized(&scratch);
    let args = ["--json", "list", "--watch"];
    let watching = Watching::start_with(&scratch, &repo, &args, &[("TM_LOG", "===")]);
    let warnings = |line: &str| serde_json::from_str::<Value>(line).unwrap()["warnings"].clone();
    assert_eq!(warnings(&watching.next()).as_array().map(Vec::len), Some(2));
    create(&scratch, &repo, "a");
    assert_eq!(warnings(&watching.next()), serde_json::json!([]));
}

#[test]
fn text_marks_each_list_after_the_first_with_when_it_was_read() {
    let scratch = Scratch::new();
    let (repo, _store, _project) = initialized(&scratch);
    let watching = Watching::start(&scratch, &repo, &["claims", "--watch"]);
    assert_eq!(watching.next(), "Held (0):");
    create(&scratch, &repo, "a");
    let marked = (0..10)
        .map(|_| watching.next())
        .find(|line| line.starts_with("-- changed, read at "));
    assert!(marked.is_some(), "no line marks the second list");
}

#[test]
fn a_claim_lapsing_prints_the_claims_again_with_no_write() {
    let scratch = Scratch::new();
    let (repo, mut store, project) = initialized(&scratch);
    let (issue, _) = store
        .create_issue(&Actor::human("jace"), project, "task", "t")
        .unwrap();
    store
        .take(&Actor::agent("claude", "jace"), issue, Some(4_000))
        .unwrap();
    drop(store);
    let watching = Watching::start(&scratch, &repo, &["--json", "claims", "--watch"]);
    let counts = |line: &str| {
        let doc: Value = serde_json::from_str(line).unwrap();
        let count = |section: &str| doc["data"][section].as_array().unwrap().len();
        (count("held"), count("lapsed"))
    };
    assert_eq!(counts(&watching.next()), (1, 0));
    assert_eq!(counts(&watching.next()), (0, 1));
}

#[test]
fn ready_reads_again_and_a_reader_closing_the_pipe_ends_it() {
    let scratch = Scratch::new();
    let (repo, _store, _project) = initialized(&scratch);
    let mut watching = Watching::start(&scratch, &repo, &["--json", "ready", "--watch"]);
    watching.next();
    create(&scratch, &repo, "a");
    assert!(watching.next().contains("\"TM-1\""));
    watching.close();
    for title in ["b", "c"] {
        create(&scratch, &repo, title);
        thread::sleep(Duration::from_millis(600));
    }
    assert!(watching.exited().success());
}

#[test]
fn a_store_removed_while_watching_ends_it_with_an_error() {
    let scratch = Scratch::new();
    let (repo, store, _project) = initialized(&scratch);
    drop(store);
    let mut watching = Watching::start(&scratch, &repo, &["--json", "list", "--watch"]);
    watching.next();
    let path = store_path(&scratch);
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let said: Value = serde_json::from_str(&watching.next()).unwrap();
    assert_eq!(said["error"], "io", "{said}");
    assert!(!watching.exited().success());
}

#[test]
fn a_reader_refused_the_store_watches_the_snapshot() {
    let scratch = Scratch::new();
    let (repo, store, _project) = initialized(&scratch);
    drop(store);
    create(&scratch, &repo, "a");
    let path = store_path(&scratch);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let watching = Watching::start(&scratch, &repo, &["--json", "list", "--watch"]);
    let first = watching.next();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(first.contains("read from the Snapshot"), "{first}");
    assert_eq!(keys(&first), ["TM-1"]);
    create(&scratch, &repo, "b");
    assert_eq!(keys(&watching.next()).len(), 2);
}
