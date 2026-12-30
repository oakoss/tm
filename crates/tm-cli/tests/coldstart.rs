//! The cold-start budget (build-plan.md, Phase 1): each read command's median
//! time over warm-cache runs of a release build, on Workspaces of 200 and
//! 10,000 Issues, with identity read from git as a session-start hook reads
//! it; `list` and `prime` are also timed in a sandbox that denies every
//! write, where they read the Snapshot. Writes are held to a budget too; on
//! macOS CI both are reported only.
//!
//! Run with `mise run coldstart`; plain `cargo test` skips it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::json;
use tm_core::finding::{Finding, Place, State};
use tm_core::{Actor, Change};
use tm_store::workspace::Workspace;
use tm_store::{Draft, Store, Taking};
use uuid::Uuid;

/// Runs per command after one warm-up; the median absorbs a noisy runner.
const RUNS: usize = 15;

/// A read command and its budget, in milliseconds, at 200 and 10,000 Issues.
/// `prime` counts every ready Issue and `list` and `ready` print every row,
/// so each grows with the Workspace.
const READS: [(&[&str], u64, u64); 14] = [
    (&["--version"], 40, 60),
    (&["show", "TM-1"], 40, 60),
    (&["history", "TM-1"], 40, 60),
    (&["--json", "history", "TM-1"], 40, 60),
    (&["prime"], 40, 100),
    (&["scheme", "show"], 40, 60),
    (&["list"], 40, 150),
    (&["ready"], 40, 150),
    (&["--json", "--version"], 40, 60),
    (&["--json", "show", "TM-1"], 40, 60),
    (&["--json", "prime"], 40, 100),
    (&["--json", "scheme", "show"], 40, 60),
    (&["--json", "list"], 40, 150),
    (&["--json", "ready"], 40, 150),
];

/// The reads a sandboxed Agent makes first, from the Snapshot, held to the
/// same budgets.
const SANDBOXED: [(&[&str], u64, u64); 4] = [
    (&["prime"], 40, 100),
    (&["list"], 40, 150),
    (&["--json", "prime"], 40, 100),
    (&["--json", "list"], 40, 150),
];

/// The budget of an ordinary write, in milliseconds, at 200 and 10,000
/// Issues. Each publishes the Snapshot: macOS clones the store, and
/// elsewhere the copy grows with it. Linux CI runners' medians ran to 116 and
/// 439 ms over 40 runs, so there it catches only a gross slowdown.
const WRITE: (u64, u64) = if cfg!(target_os = "macos") {
    (60, 75)
} else {
    (200, 600)
};

struct Bench {
    root: PathBuf,
    repo: PathBuf,
}

impl Bench {
    fn new(size: usize) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("tm-coldstart-{size}-{}", Uuid::now_v7()));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(
            root.join("gitconfig"),
            "[user]\n\temail = jace@example.com\n\tname = Jace\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let bench = Self { root, repo };
        // A commit gives prime a default branch to diff against.
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "seed"],
        ] {
            let made = bench.command("git").args(args).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        // Changed here, so prime has a file to look Findings up by.
        fs::create_dir(bench.repo.join("src")).unwrap();
        fs::write(bench.repo.join("src/changed.rs"), "").unwrap();
        bench
    }

    /// A process with identity from the fixture's git config and the Agent
    /// named, as a session-start hook runs; nothing from this session leaks
    /// in.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.root)
            .env("TM_HOME", self.root.join("tm-home"))
            .env("TM_AGENT", "claude")
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn tm(&self, args: &[&str]) -> Output {
        self.run_tm(false, args)
    }

    /// `tm`, or with `sandboxed` `tm` in a sandbox that denies every file
    /// write, as an Agent may run it: `sandbox-exec` on macOS, `bwrap` with
    /// the whole filesystem read-only elsewhere.
    fn run_tm(&self, sandboxed: bool, args: &[&str]) -> Output {
        let tm = env!("CARGO_BIN_EXE_tm");
        let mut command = if !sandboxed {
            self.command(tm)
        } else if cfg!(target_os = "macos") {
            let mut command = self.command("sandbox-exec");
            command.args(["-p", "(version 1)(allow default)(deny file-write*)", tm]);
            command
        } else {
            let mut command = self.command("bwrap");
            command
                .args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"])
                .arg("--chdir")
                .arg(&self.repo)
                .args(["--", tm]);
            command
        };
        let out = command
            .args(args)
            .output()
            .unwrap_or_else(|err| panic!("{command:?}: {err}"));
        assert!(out.status.success(), "tm {args:?}: {out:?}");
        out
    }

    /// The median of [`RUNS`] timed runs after one warm-up.
    fn median(&self, sandboxed: bool, args: &[&str]) -> Duration {
        self.run_tm(sandboxed, args);
        let mut times: Vec<Duration> = (0..RUNS)
            .map(|_| {
                let started = Instant::now();
                self.run_tm(sandboxed, args);
                started.elapsed()
            })
            .collect();
        times.sort();
        times[RUNS / 2]
    }

    /// `tm init`, then `size` Issues written through the store in one batch:
    /// a mix of Statuses and priorities, a label on each, a comment on every
    /// tenth and a `blocks` Link on every fifth.
    fn seed(&self, size: usize) -> Duration {
        let made = self.tm(&["--json", "init", "--yes", "--key", "TM"]);
        let doc: serde_json::Value = serde_json::from_slice(&made.stdout).unwrap();
        let workspace: Uuid = doc["data"]["workspace"].as_str().unwrap().parse().unwrap();
        let path = Workspace::at(&self.root.join("tm-home"), workspace).store_path();
        let mut store = Store::open(&path).unwrap();
        let project = store.project_by_key("TM").unwrap().unwrap();
        let jace = Actor::human("jace@example.com");
        let set = |field: &str, value| Change::SetField {
            field: field.into(),
            label: String::new(),
            value,
            value_label: None,
        };
        let mut drafts = Vec::new();
        let mut previous = None;
        let mut first = None;
        for n in 0..size {
            let issue = Uuid::now_v7();
            first.get_or_insert(issue);
            let mut changes = vec![
                Change::Create,
                set("type", json!("task")),
                set(
                    "title",
                    json!(format!("Issue {n} with a title of a typical length")),
                ),
                set("status", json!(["todo", "in_progress", "done"][n % 3])),
                set("priority", json!(["none", "low", "medium", "high"][n % 4])),
                Change::Add {
                    field: "labels".into(),
                    label: String::new(),
                    elem: ["cli", "store", "tui"][n % 3].into(),
                    elem_label: None,
                },
            ];
            if n % 10 == 0 {
                changes.push(Change::Comment {
                    body: "A comment of a typical length on this Issue.".into(),
                });
            }
            drafts.extend(changes.into_iter().map(|change| Draft {
                actor: jace.clone(),
                project,
                subject: issue,
                change,
            }));
            if let Some(blocker) = previous.filter(|_| n % 5 == 0) {
                drafts.push(Draft {
                    actor: jace.clone(),
                    project,
                    subject: blocker,
                    change: Change::Link {
                        link_type: tm_core::link::BLOCKS.into(),
                        target: issue,
                        present: true,
                    },
                });
            }
            previous = Some(issue);
        }
        let started = Instant::now();
        let _ = store.append_all(drafts).unwrap();
        let elapsed = started.elapsed();
        // Another session's Path Claim, so prime asks git what this checkout changes.
        let codex = Actor::agent("codex", "jace@example.com");
        let paths = Taking {
            paths: vec!["src/*.rs".into()],
            ..Taking::default()
        };
        store.take(&codex, first.unwrap(), paths).unwrap();
        // Open Findings, some on the file this checkout changes.
        for n in 0..200 {
            let at = if n % 20 == 0 {
                "src/changed.rs".to_owned()
            } else {
                format!("src/{n}.rs")
            };
            store
                .add_finding(&codex, project, finding(n, at), State::Open)
                .unwrap();
        }
        let workspace = Workspace::at(&self.root.join("tm-home"), workspace);
        store.publish_snapshot(&workspace.snapshot_path()).unwrap();
        elapsed
    }
}

fn finding(n: usize, path: String) -> Finding {
    Finding {
        text: format!("Finding {n} says what is wrong here"),
        places: vec![Place {
            path,
            lines: None,
            quoted: None,
        }],
        issue: None,
        commit: None,
        severity: None,
        class: None,
        suggestion: None,
        reviewers: Vec::new(),
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The `n`th run of a timed write; moves and links alternate, so each run
/// writes something.
fn write(name: &str, n: usize) -> Vec<&'static str> {
    match (name, n % 2) {
        ("create", _) => vec!["create", "--type", "task", "--title", "timed"],
        ("comment", _) => vec!["comment", "TM-1", "timed"],
        ("move", 0) => vec!["move", "TM-4", "in_progress"],
        ("move", _) => vec!["move", "TM-4", "todo"],
        ("link", 0) => vec!["link", "TM-7", "relates_to", "TM-8"],
        _ => vec!["unlink", "TM-7", "relates_to", "TM-8"],
    }
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// Times every read and write on a Workspace of `size` Issues; returns each
/// over its budget.
fn run(size: usize, budget: impl Fn(u64, u64) -> u64) -> Vec<String> {
    let bench = Bench::new(size);
    let seeded = bench.seed(size);
    eprintln!("{size} Issues seeded in {:.1} s", seeded.as_secs_f64());
    // A failed identity read is a warning, not an error, so a broken git
    // would drop the read the budget means to time.
    let primed: serde_json::Value =
        serde_json::from_slice(&bench.tm(&["--json", "prime"]).stdout).unwrap();
    assert_eq!(primed["warnings"], json!([]), "{primed}");
    assert_eq!(primed["data"]["findings"]["total"], 10, "{primed}");
    assert_eq!(
        primed["data"]["actor"],
        json!({"name": "claude", "agent": true, "on_behalf_of": "jace@example.com", "session": null})
    );

    let listed: serde_json::Value =
        serde_json::from_slice(&bench.run_tm(true, &["--json", "list"]).stdout).unwrap();
    assert!(
        listed["warnings"][0]
            .as_str()
            .is_some_and(|warning| warning.starts_with("read from the Snapshot published ")),
        "a sandboxed read is the Snapshot's: {}",
        listed["warnings"]
    );
    assert!(listed["data"]["total"].as_u64() > Some(0));

    let reads = READS
        .iter()
        .map(|read| (false, read))
        .chain(SANDBOXED.iter().map(|read| (true, read)));
    // The first reads on a macOS CI runner have run twice as slow as later
    // ones, so every read gets an untimed pass before the timed one.
    for (sandboxed, (args, ..)) in reads.clone() {
        bench.median(sandboxed, args);
    }

    let mut over = Vec::new();
    for (sandboxed, (args, small, large)) in reads {
        let limit = budget(*small, *large);
        let median = bench.median(sandboxed, args);
        let kind = if sandboxed { "sandbox" } else { "read" };
        let verdict = if median > Duration::from_millis(limit) {
            over.push(format!(
                "tm {} ({kind}) at {size} Issues: {:.1} ms, budget {limit} ms",
                args.join(" "),
                ms(median)
            ));
            "OVER"
        } else {
            "ok"
        };
        eprintln!(
            "{size:>6}  {kind:<7}  tm {:<24} {:>7.1} ms  (budget {limit} ms) {verdict}",
            args.join(" "),
            ms(median)
        );
    }

    for name in ["create", "comment", "move", "link"] {
        let mut times: Vec<Duration> = (0..=RUNS)
            .map(|n| {
                let started = Instant::now();
                let out = bench.tm(&write(name, n));
                let elapsed = started.elapsed();
                // A failed publish is only a warning, and would read as fast.
                assert!(out.stderr.is_empty(), "tm {name}: {out:?}");
                elapsed
            })
            .skip(1)
            .collect();
        times.sort();
        let median = times[RUNS / 2];
        let limit = budget(WRITE.0, WRITE.1);
        let verdict = if median > Duration::from_millis(limit) {
            over.push(format!(
                "tm {name} (write) at {size} Issues: {:.1} ms, budget {limit} ms",
                ms(median)
            ));
            "OVER"
        } else {
            "ok"
        };
        eprintln!(
            "{size:>6}  write    tm {name:<24} {:>7.1} ms  (budget {limit} ms) {verdict}",
            ms(median)
        );
    }
    let exported = bench.median(false, &["export", "--dated"]);
    eprintln!(
        "{size:>6}  write    tm {:<24} {:>7.1} ms  (not budgeted)",
        "export --dated",
        ms(exported)
    );
    over
}

#[test]
#[ignore = "times a release build; run with `mise run coldstart`"]
fn commands_meet_the_cold_start_budget() {
    assert!(
        Path::new(env!("CARGO_BIN_EXE_tm"))
            .components()
            .any(|part| part.as_os_str() == "release"),
        "the budget is for release builds; run `mise run coldstart`"
    );
    let mut over = run(200, |small, _| small);
    over.extend(run(10_000, |_, large| large));
    // Shared macOS CI runners have run whole jobs two to three times slow,
    // so there the budget is reported; Linux CI and local runs hold it.
    if cfg!(target_os = "macos") && std::env::var_os("CI").is_some() {
        if !over.is_empty() {
            eprintln!("over budget, reported only:\n{}", over.join("\n"));
        }
        return;
    }
    assert!(over.is_empty(), "over budget:\n{}", over.join("\n"));
}
