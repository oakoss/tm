//! Findings where files are touched: `tm list --path`, `tm prime` and what
//! `tm show` says of an Issue's (ADR 0024, Commands and where Findings show).

use std::fs;
use std::path::PathBuf;
use std::process::Output;

use serde_json::{Value, json};
use tm_core::Actor;
use tm_store::workspace::{RepoFile, Workspace};
use tm_store::{Store, Taking};

use crate::support::{Scratch, agent, data, doc, git, initialized, ok, text, tm, workspace_dir};

struct Repo {
    scratch: Scratch,
    dir: PathBuf,
}

impl Repo {
    /// A repo with Issues TM-1 to TM-3, its files committed.
    fn new() -> Self {
        let scratch = Scratch::new();
        let (dir, store, _) = initialized(&scratch);
        drop(store);
        let repo = Self { scratch, dir };
        fs::create_dir_all(repo.dir.join("src/net")).unwrap();
        for file in ["src/a.rs", "src/net/b.rs", "src/network.rs"] {
            fs::write(repo.dir.join(file), "one\n").unwrap();
        }
        for title in ["one", "two", "three"] {
            ok(repo.run(&["create", "--type", "task", "--title", title]));
        }
        ok(git(&repo.scratch, &repo.dir, &["add", "."]));
        ok(git(&repo.scratch, &repo.dir, &["commit", "-qm", "files"]));
        repo
    }

    fn run(&self, args: &[&str]) -> Output {
        tm(&self.scratch, &self.dir, args)
    }

    fn say(&self, args: &[&str]) -> String {
        text(&ok(self.run(args)).stdout)
    }

    /// Adds a Finding at `at`, and gives its id.
    fn add(&self, what: &str, at: &str, more: &[&str]) -> String {
        let args = [&["--json", "finding", "add", what, "--at", at], more].concat();
        let id = data(&self.run(&args))["finding"]["id"]
            .as_str()
            .unwrap()
            .replace('-', "");
        id[id.len() - 12..].to_owned()
    }
}

#[test]
fn list_by_path_gives_the_issues_and_findings_that_touch_it() {
    let repo = Repo::new();
    assert_eq!(
        repo.say(&["findings", "--path", "src"]),
        "no Findings in this repo's Projects\n"
    );
    let claim = |issue: &str, paths: &str| {
        let args = ["claim", issue, "--paths", paths];
        ok(agent(&repo.scratch, &repo.dir, "claude", &args)
            .output()
            .unwrap());
    };
    claim("TM-1", "src/net/**");
    claim("TM-2", "src/a.rs");
    let open = repo.add("leaks", "src/net/b.rs:1", &["--issue", "TM-3"]);
    let fixed = repo.add("was slow", "src/net/b.rs", &[]);
    ok(repo.run(&["finding", "fix", &fixed]));
    repo.add("elsewhere", "src/network.rs", &[]);

    let listed = repo.say(&["list", "--path", "src/net/b.rs"]);
    assert_eq!(
        listed,
        format!(
            "TM-1  todo  none  one\nFindings on src/net/b.rs (1):\n  {open}  -  src/net/b.rs:1  leaks  (TM-3)\n"
        )
    );
    // A directory takes in what is under it, not its namesakes.
    let under = data(&repo.run(&["--json", "list", "--path", "./src/net/"]));
    assert_eq!(
        (&under["total"], &under["issues"][0]["key"]),
        (&json!(1), &json!("TM-1"))
    );
    assert_eq!(under["findings"].as_array().unwrap().len(), 1);
    let src = data(&repo.run(&["--json", "list", "--path", "src"]));
    assert_eq!(
        (&src["total"], src["findings"].as_array().unwrap().len()),
        (&json!(2), 2)
    );
    let all = data(&repo.run(&["--json", "list", "--path", "src/net", "--all"]));
    assert_eq!(
        all["findings"].as_array().unwrap().len(),
        2,
        "the settled one too"
    );
    // A Claim's glob counts where it can cover a file under the directory.
    claim("TM-3", "**/b.rs");
    let keys = |path: &str| {
        let listed = data(&repo.run(&["--json", "list", "--path", path]));
        let keys = listed["issues"].as_array().unwrap().iter();
        let mut keys: Vec<String> = keys.map(|i| i["key"].as_str().unwrap().into()).collect();
        keys.sort();
        keys
    };
    assert_eq!(keys("src"), ["TM-1", "TM-2", "TM-3"]);
    assert_eq!(keys("src/net"), ["TM-1", "TM-3"]);
    assert_eq!(keys("src/a.rs"), ["TM-2"], "a file is no directory");
    // The filter narrows the Issues as it does without a path.
    let none = repo.say(&["list", "--path", "src/a.rs", "status:done"]);
    assert_eq!(none, "no Issues match\n");

    assert_eq!(data(&repo.run(&["--json", "list"])).get("findings"), None);
    let outside = repo.run(&["--json", "list", "--path", "../x"]);
    assert_eq!(doc(&outside)["field"], "path", "{outside:?}");
}

#[test]
fn list_by_path_reads_a_file_path_field() {
    let repo = Repo::new();
    let scheme = workspace_dir(&repo.scratch, &repo.dir).join("scheme.toml");
    fs::write(scheme, "[fields.files]\ntype = \"file_paths\"\n").unwrap();
    ok(repo.run(&["edit", "TM-2", "--add", "files=src/net/b.rs"]));
    // A label spelled as a path is no path.
    ok(repo.run(&["edit", "TM-3", "--label", "src/net/b.rs"]));
    let listed = repo.say(&["list", "--path", "src/net"]);
    assert_eq!(listed, "TM-2  todo  none  two\n");
}

#[test]
fn prime_shows_a_few_open_findings_on_changed_files() {
    let repo = Repo::new();
    let quiet = repo.say(&["prime"]);
    assert!(!quiet.contains("Findings"), "{quiet}");
    let fixed = repo.add("fixed", "src/a.rs", &[]);
    ok(repo.run(&["finding", "fix", &fixed]));
    repo.add("not touched", "src/net/b.rs", &[]);
    assert!(
        !repo.say(&["prime"]).contains("Findings"),
        "no file is changed"
    );

    fs::write(repo.dir.join("src/a.rs"), "two\n").unwrap();
    assert!(
        !repo.say(&["prime"]).contains("Findings"),
        "none open is on it"
    );
    let long = "x".repeat(200);
    let deep = format!("{}end.rs:4", "deep/".repeat(20));
    let last = repo.add(&long, &deep, &["--at", "src/a.rs", "--severity", "high"]);
    let primed = repo.say(&["prime"]);
    let cut = format!("{}…", "x".repeat(45));
    assert!(
        primed.contains(&format!(
            "Open Findings on your changes (1):\n  {last}  high  …eep/deep/deep/deep/deep/deep/end.rs:4 +1  {cut}\n"
        )),
        "a later place counts, and both are cut: {primed}"
    );
    for n in 0..5 {
        repo.add(&format!("number {n}"), "src/a.rs", &[]);
    }
    let primed = repo.say(&["prime"]);
    assert!(
        primed.contains("Open Findings on your changes (6):\n"),
        "{primed}"
    );
    assert!(
        primed.contains("number 4") && !primed.contains(&cut),
        "the newest: {primed}"
    );
    assert!(
        primed.contains("  and 1 more: tm findings --path FILE\n"),
        "{primed}"
    );
    let primed = data(&repo.run(&["--json", "prime"]));
    assert_eq!(primed["findings"]["total"], 6);
    assert_eq!(primed["findings"]["findings"].as_array().unwrap().len(), 5);
}

#[test]
fn prime_says_when_git_cannot_tell_what_is_changed() {
    let repo = Repo::new();
    repo.add("open", "src/a.rs", &[]);
    fs::write(repo.dir.join(".git/index"), "damaged").unwrap();
    let primed = doc(&repo.run(&["--json", "prime"]));
    let warnings = primed["warnings"].to_string();
    assert!(
        warnings.contains("open Findings: cannot list"),
        "{warnings}"
    );
    assert_eq!(
        primed["data"]["findings"],
        json!({ "findings": [], "total": 0 })
    );
}

#[test]
fn show_names_the_settled_and_the_findings_deferred_to_an_issue() {
    let repo = Repo::new();
    let one = repo.add("left alone", "src/a.rs", &["--issue", "TM-1"]);
    ok(repo.run(&["finding", "accept", &one, "on purpose"]));
    let two = repo.add("for later", "src/a.rs", &["--issue", "TM-1"]);
    ok(repo.run(&["finding", "defer", &two, "--issue", "TM-2"]));

    let shown = repo.say(&["show", "TM-1"]);
    assert!(
        shown.contains(
            "Findings (1 accepted, 1 deferred):\n  the settled: tm findings --issue TM-1 --state all\n"
        ),
        "{shown}"
    );
    assert!(!shown.contains("deferred here"), "{shown}");
    // The reason is what a reader of the settled ones is after.
    let settled = repo.say(&["findings", "--issue", "TM-1", "--state", "all"]);
    assert_eq!(
        settled,
        format!(
            "{two}  -  src/a.rs  for later  (TM-1, deferred to TM-2)\n{one}  -  src/a.rs  left alone  (TM-1, accepted: on purpose)\n"
        )
    );
    let carrier = repo.say(&["show", "TM-2"]);
    assert!(
        carrier.contains(&format!(
            "Findings deferred here (1):\n  {two}  -  src/a.rs  for later  (TM-1, deferred to TM-2)\n"
        )),
        "{carrier}"
    );
    let carrier = data(&repo.run(&["--json", "show", "TM-2"]));
    assert_eq!(carrier["findings"], json!([]));
    assert_eq!(carrier["carried_findings"][0]["text"], "for later");
    ok(repo.run(&["finding", "reopen", &two]));
    let carrier = data(&repo.run(&["--json", "show", "TM-2"]));
    assert_eq!(carrier["carried_findings"], Value::Array(Vec::new()));

    let open = repo.say(&["show", "TM-1"]);
    let listed = format!("  {two}  -  src/a.rs  for later  (TM-1)\n  the settled: ");
    assert!(open.contains(&listed), "{open}");
}

#[test]
fn findings_are_found_in_every_project_the_repo_maps_and_no_other() {
    let repo = Repo::new();
    let map = repo.dir.join(".config/tm.toml");
    let file = RepoFile::parse(&fs::read_to_string(&map).unwrap()).unwrap();
    let at = Workspace::at(&repo.scratch.home(), file.workspace).store_path();
    let mut store = Store::open(&at).unwrap();
    let jace = Actor::human("jace");
    for key in ["TUI", "WEB"] {
        store.create_project(&jace, key, key).unwrap();
    }
    drop(store);
    let mapped = fs::read_to_string(&map).unwrap();
    let with =
        |key: &str| format!("{mapped}\n[[paths]]\nprefix = \"other\"\nproject = \"{key}\"\n");
    let other = repo.dir.join("other");
    fs::create_dir(&other).unwrap();
    for key in ["TUI", "WEB"] {
        fs::write(&map, with(key)).unwrap();
        let args = ["finding", "add", key, "--at", "src/a.rs"];
        ok(tm(&repo.scratch, &other, &args));
    }
    fs::write(&map, with("TUI")).unwrap();
    repo.add("TM", "src/a.rs", &[]);
    fs::write(repo.dir.join("src/a.rs"), "two\n").unwrap();
    // A Claim on src/** in a Project mapped here, and in one of another repo.
    let mut store = Store::open(&at).unwrap();
    for key in ["TUI", "WEB"] {
        let project = store.project_by_key(key).unwrap().unwrap();
        let (issue, _) = store.create_issue(&jace, project, "task", key).unwrap();
        let paths = Taking {
            paths: vec!["src/**".into()],
            ..Taking::default()
        };
        store
            .take(&Actor::agent("codex", "jace"), issue, paths)
            .unwrap();
    }
    drop(store);

    let texts = |found: &Value| {
        let found = found.as_array().unwrap().iter();
        let mut texts: Vec<String> = found.map(|f| f["text"].as_str().unwrap().into()).collect();
        texts.sort();
        texts
    };
    for dir in [&repo.dir, &other] {
        let listed = data(&tm(
            &repo.scratch,
            dir,
            &["--json", "list", "--path", "src"],
        ));
        assert_eq!(
            texts(&listed["findings"]),
            ["TM", "TUI"],
            "{}",
            dir.display()
        );
        assert_eq!(listed["total"], 1, "{listed}");
        assert_eq!(listed["issues"][0]["key"], "TUI-1");
        let primed = data(&tm(&repo.scratch, dir, &["--json", "prime"]));
        assert_eq!(texts(&primed["findings"]["findings"]), ["TM", "TUI"]);
        let args = ["--json", "findings", "--path", "src/a.rs"];
        let found = data(&tm(&repo.scratch, dir, &args));
        assert_eq!(
            texts(&found["findings"]),
            ["TM", "TUI"],
            "as prime counts them"
        );
    }
    // The newest is shown whichever Project it is in.
    for n in 0..5 {
        repo.add(&format!("older {n}"), "src/a.rs", &[]);
    }
    ok(tm(
        &repo.scratch,
        &other,
        &["finding", "add", "newest", "--at", "src/a.rs"],
    ));
    let primed = data(&repo.run(&["--json", "prime"]));
    let shown = &primed["findings"]["findings"];
    assert_eq!(shown[0]["text"], "newest");
    assert_eq!(shown[1]["text"], "older 4", "not its Project's others");
}

#[test]
fn prime_keeps_a_renamed_files_findings_before_and_after_the_commit() {
    let repo = Repo::new();
    repo.add("on the old name", "src/a.rs", &[]);
    ok(git(&repo.scratch, &repo.dir, &["switch", "-qc", "rename"]));
    ok(git(
        &repo.scratch,
        &repo.dir,
        &["mv", "src/a.rs", "src/z.rs"],
    ));
    assert!(repo.say(&["prime"]).contains("on the old name"));
    ok(git(&repo.scratch, &repo.dir, &["commit", "-qm", "rename"]));
    assert!(repo.say(&["prime"]).contains("on the old name"));
}

#[test]
fn a_long_reason_is_cut_in_a_list_and_whole_when_shown() {
    let repo = Repo::new();
    let id = repo.add("x", "src/a.rs", &[]);
    let reason = "why ".repeat(50);
    ok(repo.run(&["finding", "accept", &id, reason.trim()]));
    let listed = repo.say(&["findings", "--state", "accepted"]);
    assert!(listed.ends_with("…)\n") && listed.len() < 160, "{listed}");
    assert!(repo.say(&["finding", "show", &id]).contains(reason.trim()));
}

#[test]
fn a_search_by_path_warns_when_no_project_the_repo_maps_is_held() {
    let repo = Repo::new();
    repo.add("open", "src/a.rs", &[]);
    let searches = [["list", "--path", "src"], ["findings", "--path", "src"]];
    let warned = |args: &[&str]| {
        let answer = doc(&ok(repo.run(&[&["--json"], args].concat())));
        let warnings = answer["warnings"].as_array().unwrap().iter();
        warnings
            .filter(|w| w.as_str().unwrap().contains("NOPE"))
            .count()
    };
    for search in &searches {
        assert_eq!(warned(search), 0, "{search:?}");
    }
    let map = repo.dir.join(".config/tm.toml");
    let mapped = fs::read_to_string(&map).unwrap();
    fs::write(
        &map,
        mapped.replace("project = \"TM\"", "project = \"NOPE\""),
    )
    .unwrap();
    for search in &searches {
        assert_eq!(warned(search), 1, "{search:?}");
    }
    assert_eq!(
        warned(&["list"]),
        0,
        "without a path it reads the Workspace"
    );
}

#[test]
fn findings_counts_what_matched_apart_from_what_is_held() {
    let repo = Repo::new();
    repo.add("leaks", "src/a.rs:1", &["--issue", "TM-1"]);
    repo.add("slow", "src/b.rs", &[]);
    let fixed = repo.add("typo", "docs/a.md", &[]);
    ok(repo.run(&["finding", "fix", &fixed]));

    for (args, total, held) in [
        (&["findings"][..], 2, 3),
        (&["findings", "--state", "fixed"], 1, 3),
        (&["findings", "--state", "all"], 3, 3),
        (&["findings", "--path", "src/a.rs"], 1, 3),
        (&["findings", "nosuchword"], 0, 3),
        (&["findings", "--issue", "TM-1"], 1, 1),
        (&["findings", "--issue", "TM-2"], 0, 0),
    ] {
        let found = data(&repo.run(&[&["--json"], args].concat()));
        assert_eq!(
            found["findings"].as_array().unwrap().len(),
            total,
            "{args:?}"
        );
        assert_eq!(
            (&found["total"], &found["held"]),
            (&json!(total), &json!(held)),
            "{args:?}"
        );
    }
    assert_eq!(
        repo.say(&["findings", "nosuchword"]),
        "no Findings match, of 3; --state all includes the settled ones\n"
    );
    assert_eq!(
        repo.say(&["findings", "nosuchword", "--state", "all"]),
        "no Findings match, of 3\n"
    );
}
