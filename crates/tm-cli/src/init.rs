//! `tm init`: a Workspace dedicated to the repo, mapped by `.config/tm.toml`.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use serde_json::json;
use tm_core::Scheme;
use tm_store::scheme_file::{self, REPO_FILE as SCHEME_FILE};
use tm_store::workspace::{self, BranchPrefix, RepoFile, Workspace, WorkspaceError};
use uuid::Uuid;

use crate::error::CliError;
use crate::output::Output;
use crate::preset::{self, Choices, Preset};
use crate::prompt::{Prompt, ask, human, print_now, prompt, stopped};
use crate::repo_files::{self, NewFile, check_git_sees, check_shareable, failed, left_behind};
use crate::{fields, here, identity, instructions, recover};

const REPO_FILE: &str = ".config/tm.toml";

pub(crate) struct Init {
    pub(crate) key: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) yes: bool,
}

/// An `init` refusal: a check failed, or the file was not confirmed.
pub(crate) fn refused(message: String) -> CliError {
    CliError::new("init_refused", message)
}

/// Runs `tm init` in the working directory. Everything that can be checked
/// is checked before the file is shown; nothing is written until it is
/// confirmed, and the Workspace is made before the file that names it and
/// removed again if the file cannot be. In JSON mode nothing is shown or
/// asked, so `--yes` is the confirmation.
pub(crate) fn run(init: &Init, json: bool) -> Result<Output, CliError> {
    let cwd = std::env::current_dir()
        .map_err(|err| CliError::new("io", format!("working directory: {err}")))?;
    let root = workspace::repo_root(&cwd)?.ok_or_else(|| {
        refused("tm init runs inside a git repository; none contains this directory".into())
    })?;
    let home = workspace::home(std::env::var_os("TM_HOME"), std::env::home_dir())?;
    if let Some(found) = workspace::discover(&cwd)? {
        return already_mapped(&home, &found, init, json);
    }
    check_not_below_home_repo(&cwd, &root).map_err(refused)?;
    let identity = identity::required_in(identity::env, &root)?;
    check_shareable(&root, REPO_FILE).map_err(refused)?;
    let asks = init.asks(json);
    let (key, name) = project(&root, init, asks).map_err(refused)?;
    let workspace_id = Uuid::now_v7();
    let workspace_dir = Workspace::at(&home, workspace_id).dir;
    let (scheme, preset) = scheme(&root, &workspace_dir, &key, asks.then_some(prompt))?;
    let beads = recover::beads(
        &root,
        (&key, &name[..]),
        (&identity.actor, &scheme),
        asks.then_some(prompt),
    )?;
    let file = RepoFile {
        workspace: workspace_id,
        project: key.clone(),
        paths: Vec::new(),
        claim_expiry: None,
        branch_prefix: BranchPrefix::Auto,
        views: preset.map_or_else(Vec::new, |preset| preset.views(None)),
    };
    // The Scheme first, so no repo file ever maps a Project without it.
    let mut files: Vec<NewFile> = (preset.iter())
        .map(|preset| NewFile {
            name: SCHEME_FILE.to_owned(),
            text: preset.scheme(&key),
        })
        .collect();
    files.push(NewFile {
        name: REPO_FILE.to_owned(),
        text: file.render(),
    });
    confirmed(&files, init.yes, json).map_err(refused)?;
    let lines = lines(&root, asks);
    // The repo may have changed while the prompt waited.
    if let Some(found) = workspace::discover(&cwd)? {
        return Err(refused(format!(
            "{} appeared while waiting; {REPO_FILE} not written",
            found.path.display()
        )));
    }
    let (workspace, store) = Workspace::create(&home, file.workspace)?;
    let mut store = store.with_scheme(scheme);
    let finished = store
        .create_project(&identity.actor, &key, &name)
        .map_err(CliError::from)
        .and_then(|(_, op)| repo_files::write(&root, &files, || Ok(())).map(|()| op.op_id));
    let batch = match finished {
        Ok(batch) => batch,
        Err(err) => {
            drop(store);
            return Err(clean_up_after(err, &workspace));
        }
    };
    let mut created = created(&workspace, &key, (&root, &files), batch);
    created.warnings = identity.warnings;
    recover::write_beads(&mut created, &mut store, beads, &identity.actor);
    created.warnings.extend(here::publish(&store, &workspace));
    drop(store);
    let mut commit: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    if preset.is_none() && repo_files::untracked(&root, SCHEME_FILE) {
        commit.insert(0, SCHEME_FILE);
    }
    if !asks && !root.join(SCHEME_FILE).exists() {
        point_at_presets(&mut created);
    }
    Ok(with_lines(created, lines, &commit))
}

fn created(
    workspace: &Workspace,
    key: &str,
    (root, files): (&Path, &[NewFile]),
    batch: Uuid,
) -> Output {
    Output::new(
        format!(
            "Created Workspace {} at {} with Project {key}, and wrote {}\n",
            workspace.id,
            workspace.dir.display(),
            repo_files::names(files)
        ),
        json!({
            "created": true,
            "workspace": workspace.id,
            "dir": workspace.dir.display().to_string(),
            "project": key,
            "file": root.join(REPO_FILE).display().to_string(),
            "batch": batch,
        }),
    )
}

/// The Scheme the new Project starts under, and the Preset a person chose for
/// it. A repo that already has a Scheme file is offered none.
fn scheme(
    root: &Path,
    workspace_dir: &Path,
    key: &str,
    prompt: Option<impl Prompt>,
) -> Result<(Scheme, Option<&'static Preset>), CliError> {
    let mut texts = scheme_file::read_texts(workspace_dir, Some(root))?;
    let mut preset = None;
    if let (Some((_, None)), Some(mut prompt)) = (&texts.repo, prompt) {
        let choices = Choices::over(&texts, &[key], key);
        let keeps = "for tm's built-in types and Statuses";
        preset = preset::choose(&choices, keeps, &mut prompt).map_err(refused)?;
        if let Some(preset) = preset {
            check_shareable(root, SCHEME_FILE).map_err(refused)?;
            texts = preset.applied(&texts, key);
        }
    }
    let scheme = texts.resolve_all(&[key])?.of(key).scheme;
    Ok((scheme, preset))
}

/// Whether the repo mapped from `dir` has no Scheme file, rather than one tm
/// cannot read.
fn lacks_scheme(workspace: &Workspace, dir: &Path) -> bool {
    scheme_file::read_texts(&workspace.dir, Some(dir))
        .is_ok_and(|texts| matches!(texts.repo, Some((_, None))))
}

/// Tells whoever was not asked how a person chooses a Preset.
fn point_at_presets(output: &mut Output) {
    output.text.push_str(
        "To choose a Preset's types and Statuses, a person runs tm init, without --yes, from \
         their own terminal\n",
    );
    output.data["choose_preset"] = json!("tm init");
}

/// tm's instruction lines for the repo at `root`, put to a person when
/// `asks`; nothing is written until [`with_lines`].
fn lines(root: &Path, asks: bool) -> instructions::Offer {
    let mut offer = instructions::offer(root);
    if asks {
        offer.ask(ask);
    }
    offer
}

/// `output` with the instruction lines written on a yes and reported, and
/// the files to commit, `needed` among them.
fn with_lines(mut output: Output, mut offer: instructions::Offer, needed: &[&str]) -> Output {
    offer.write();
    let mut commit = needed.to_vec();
    commit.extend(offer.needs_commit());
    instructions::report(&mut output, offer);
    if !commit.is_empty() {
        let _ = writeln!(output.text, "Commit {}", commit.join(" and "));
    }
    output.data["commit"] = json!(commit);
    output
}

/// Removes the Workspace a failed `init` made, naming whatever it could not.
fn clean_up_after(mut err: CliError, workspace: &Workspace) -> CliError {
    if let Err(cleanup) = fs::remove_dir_all(&workspace.dir) {
        err.message = format!(
            "{}; Workspace {} at {} was left behind ({cleanup}) and nothing names it, so remove it",
            err.message,
            workspace.id,
            workspace.dir.display()
        );
        err = left_behind(err, &workspace.dir);
    }
    err
}

/// A git repo at `$HOME` holds unrelated directories, so init from one of
/// them most likely ran before that directory's own `git init`. A `$HOME`
/// that does not exist cannot be the repo root.
fn check_not_below_home_repo(cwd: &Path, root: &Path) -> Result<(), String> {
    let Some(home) = std::env::home_dir() else {
        return Ok(());
    };
    if !home.is_absolute() {
        return Err(format!(
            "the home directory must be an absolute path, not \"{}\"",
            home.display()
        ));
    }
    let user_home = match fs::canonicalize(&home) {
        Ok(path) => path,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(());
        }
        Err(err) => {
            return Err(format!(
                "the home directory {}: {err}; set HOME to a directory tm can read",
                home.display()
            ));
        }
    };
    let cwd = fs::canonicalize(cwd).map_err(|err| format!("working directory: {err}"))?;
    if root == user_home && cwd != user_home {
        return Err(format!(
            "{} is inside the git repository at your home directory {}; run git init here first, or run tm init from {} to map your home directory",
            cwd.display(),
            user_home.display(),
            user_home.display()
        ));
    }
    Ok(())
}

/// Reports the mapping a repo file already makes, after checking that git
/// shares the file and that its Workspace and every Project it names exist,
/// and offers a Preset where there is no Scheme file, then tm's instruction
/// lines.
fn already_mapped(
    home: &Path,
    found: &workspace::Found,
    init: &Init,
    json: bool,
) -> Result<Output, CliError> {
    check_spelling(found).map_err(refused)?;
    let root = workspace::repo_root(&found.dir)?.unwrap_or_else(|| found.dir.clone());
    if let Ok(relative) = found.path.strip_prefix(&root) {
        check_git_sees(&root, &relative.to_string_lossy()).map_err(refused)?;
    }
    let asks = init.asks(json);
    let ((workspace, store), restored) = opened(home, found, &root, asks)?;
    let keys = std::iter::once(&found.file.project)
        .chain(found.file.paths.iter().map(|mapping| &mapping.project));
    for key in keys {
        let missing = match store.project_by_key(key) {
            Ok(held) => held.is_none().then(|| {
                refused(format!(
                    "{} names Project {key}, which Workspace {} does not have",
                    found.path.display(),
                    workspace.id
                ))
            }),
            Err(err) => Some(err.into()),
        };
        if let Some(err) = missing {
            return Err(match restored {
                Some(restored) => with_restored(err, restored),
                None => err,
            });
        }
    }
    let mut text = format!(
        "{} already maps {} to Workspace {} and Project {}\n",
        found.path.display(),
        found.dir.display(),
        workspace.id,
        found.file.project
    );
    if init.key.is_some() || init.name.is_some() {
        text.push_str("--key and --name apply only when a Workspace is created; nothing changed\n");
    }
    let mut mapped = Output::new(
        text,
        json!({
            "created": false,
            "workspace": workspace.id,
            "dir": workspace.dir.display().to_string(),
            "project": found.file.project,
            "file": found.path.display().to_string(),
        }),
    );
    let mut commit = Vec::new();
    if let Some(restored) = restored {
        // A clone joining the repo's Workspace is not where its Scheme is
        // chosen, so none is offered.
        mapped.text.insert_str(0, &restored.text);
        mapped.data["restored"] = restored.data;
        mapped.warnings = restored.warnings;
    } else if asks && !found.dir.join(SCHEME_FILE).exists() {
        drop(store);
        commit = offer_preset(&mut mapped, &root)?;
    } else if !asks && lacks_scheme(&workspace, &found.dir) {
        point_at_presets(&mut mapped);
    }
    let commit: Vec<&str> = commit.iter().map(String::as_str).collect();
    Ok(with_lines(mapped, lines(&root, asks), &commit))
}

/// Offers a Preset to the mapped repo at `root`, adding what came of it to
/// `mapped`; the files it wrote.
fn offer_preset(mapped: &mut Output, root: &Path) -> Result<Vec<String>, CliError> {
    let (here, fault) = here::read_past_scheme()?;
    let blocked = match fault {
        Some(fault) => Err(fault.to_string()),
        None => preset::scheme_name(&here, root)
            .and_then(|name| check_shareable(root, &name).map(|()| name)),
    };
    let scheme_name = match blocked {
        Ok(name) => name,
        Err(why) => {
            mapped.warnings.extend(here.warnings);
            (mapped.warnings).push(format!(
                "{why}; no Preset is offered until that is put right"
            ));
            return Ok(Vec::new());
        }
    };
    // The end of input keeps what the repo has, as Enter does.
    let mut typed = |question: &str| Ok(prompt(question)?.or_else(|| Some(String::new())));
    match preset::offer(&here, (root, scheme_name), &mut typed, ask) {
        Ok(offered) => {
            mapped.warnings.extend(here.warnings);
            mapped.text.push_str(&offered.text);
            Ok(offered.wrote)
        }
        Err(err) => Err(err.warned(here.warnings)),
    }
}

/// The Workspace `found` names. One this machine lacks is restored from an
/// export a person gives, with what the import printed; otherwise its error
/// also says how to start over.
fn opened(
    home: &Path,
    found: &workspace::Found,
    root: &Path,
    asks: bool,
) -> Result<((Workspace, tm_store::Store), Option<Output>), CliError> {
    match workspace::workspace_for(home, found) {
        Err(err @ WorkspaceError::UnknownWorkspace { .. }) => {
            let restored = if asks {
                recover::restore(&found.path, &found.file.workspace.to_string(), prompt)?
            } else {
                None
            };
            let Some(restored) = restored else {
                return Err(start_over(CliError::from(err), &found.path, root));
            };
            match workspace::workspace_for(home, found) {
                Ok(opened) => Ok((opened, Some(restored))),
                Err(err) => Err(with_restored(err.into(), restored)),
            }
        }
        opened => Ok((opened?, None)),
    }
}

/// `err` saying how a person could start over without the Workspace. Only a
/// person decides that, since the new Workspace would not be the one the
/// repo shares.
fn start_over(mut err: CliError, file: &Path, root: &Path) -> CliError {
    // `:/` makes git read the path from the repo root, wherever init ran; the
    // file init writes may not be the one removed, such as a `.tm.toml`.
    let file = file.strip_prefix(root).unwrap_or(file);
    let steps = [
        format!(
            "git rm -q {}",
            fields::quoted(&format!(":/{}", file.to_string_lossy()))
        ),
        "tm init".to_owned(),
        format!("git add :/{REPO_FILE}"),
    ];
    let _ = write!(
        err.message,
        "; if nobody has an export, a person may start a new Workspace instead: {}, then commit",
        steps.join(", ")
    );
    err.with("start_over", steps.to_vec())
}

/// `err`, after a restore that worked, still reporting what it restored.
fn with_restored(err: CliError, restored: Output) -> CliError {
    let mut warnings = vec![restored.text.trim_end().to_owned()];
    warnings.extend(restored.warnings);
    err.warned(warnings).with("restored", restored.data)
}

/// The new Project's key and name, asked when `asks`.
fn project(root: &Path, init: &Init, asks: bool) -> Result<(String, String), String> {
    let dir_name = root
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    named(
        dir_name,
        init.key.clone(),
        init.name.clone(),
        asks.then_some(prompt),
    )
}

/// The key and name, each suggested from `dir_name`. `prompt`, given only
/// for a person at a terminal, asks for whichever the flags left out; it
/// returns the typed line, or `None` at end of input.
fn named(
    dir_name: String,
    key: Option<String>,
    name: Option<String>,
    mut prompt: Option<impl FnMut(&str) -> Result<Option<String>, String>>,
) -> Result<(String, String), String> {
    let suggested = default_key(&dir_name);
    let key = match (key, prompt.as_mut()) {
        (Some(key), _) => {
            let key = key.to_ascii_uppercase();
            check_key(&key)?;
            key
        }
        (None, Some(prompt)) => ask_key(prompt, suggested.as_deref())?,
        (None, None) => suggested.ok_or_else(|| {
            format!("cannot make a Project key from {dir_name:?}; pass one, such as --key TM")
        })?,
    };
    let name = match (name, prompt) {
        (Some(name), _) => name,
        (None, Some(mut prompt)) => {
            let typed = prompt(&format!("Project name [{dir_name}]: "))?.ok_or_else(stopped)?;
            if typed.is_empty() { dir_name } else { typed }
        }
        (None, None) => dir_name,
    };
    if name.trim().is_empty() {
        return Err("the Project name cannot be blank; pass one with --name".into());
    }
    Ok((key, name))
}

/// Asks until a valid key or Enter on a suggestion, saying why a typed one
/// was refused.
fn ask_key(
    prompt: &mut impl FnMut(&str) -> Result<Option<String>, String>,
    suggested: Option<&str>,
) -> Result<String, String> {
    let question = match suggested {
        Some(key) => format!("Project key [{key}]: "),
        None => "Project key: ".to_owned(),
    };
    let mut asking = question.clone();
    loop {
        let typed = prompt(&asking)?.ok_or_else(stopped)?;
        let key = match (typed.as_str(), suggested) {
            ("", Some(key)) => return Ok(key.to_owned()),
            ("", None) => Err("a Project key is needed".to_owned()),
            (typed, _) => {
                let key = typed.to_ascii_uppercase();
                check_key(&key).map(|()| key)
            }
        };
        match key {
            Ok(key) => return Ok(key),
            Err(reason) => asking = format!("{reason}\n{question}"),
        }
    }
}

fn check_key(key: &str) -> Result<(), String> {
    if tm_core::project::is_key(key) {
        Ok(())
    } else {
        Err(format!(
            "{key:?} is not a Project key: a letter, then 1 to 9 letters or digits"
        ))
    }
}

/// A case-insensitive disk finds `.config/TM.toml` as `.config/tm.toml`, but
/// git records the name on disk, which a case-sensitive clone does not find.
fn check_spelling(found: &workspace::Found) -> Result<(), String> {
    let relative = found.path.strip_prefix(&found.dir).map_err(|_| {
        format!(
            "{} is outside {}",
            found.path.display(),
            found.dir.display()
        )
    })?;
    let mut dir = found.dir.clone();
    for part in relative.components() {
        let name = part.as_os_str();
        let spelled = fs::read_dir(&dir)
            .map_err(|err| failed(&dir, &err))?
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().eq_ignore_ascii_case(name))
            .map(|entry| entry.file_name());
        if spelled.as_deref() != Some(name) {
            return Err(format!(
                "{} is spelled {} on disk; git records that name, so rename it to {}",
                dir.join(name).display(),
                spelled.unwrap_or_default().display(),
                name.display()
            ));
        }
        dir.push(name);
    }
    Ok(())
}

/// A short Project key from the directory name: the initials of its words,
/// or the first 3 letters of a single word, or `None` when that is not a key.
fn default_key(dir_name: &str) -> Option<String> {
    let words = words(dir_name);
    let key: String = match words.as_slice() {
        [word] => word.chars().take(3).collect(),
        words => words
            .iter()
            .filter_map(|word| word.chars().next())
            .take(10)
            .collect(),
    };
    let key = key.to_ascii_uppercase();
    tm_core::project::is_key(&key).then_some(key)
}

/// `name` split into ASCII letters and digits at anything else and where a
/// lowercase letter meets an uppercase one, as in `myRepo`.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut previous = None;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            previous = None;
            continue;
        }
        let starts = match previous {
            None => true,
            Some(before) => char::is_ascii_lowercase(&before) && c.is_ascii_uppercase(),
        };
        match words.last_mut() {
            Some(word) if !starts => word.push(c),
            _ => words.push(c.to_string()),
        }
        previous = Some(c);
    }
    words
}

/// Shows the files and asks, unless `--yes` confirms them already. JSON mode
/// shows and asks nothing.
fn confirmed(files: &[NewFile], yes: bool, json: bool) -> Result<(), String> {
    if json {
        return if yes {
            Ok(())
        } else {
            Err(format!("{REPO_FILE} not written: confirm with --yes"))
        };
    }
    let diff: String = (files.iter())
        .map(|file| crate::diff::unified(&file.name, None, &file.text))
        .collect();
    if yes {
        return print_now(&diff);
    }
    if !human() {
        print_now(&diff)?;
        let why = if identity::agent_detected(identity::env) {
            "confirm with --yes, or a person runs tm init from their own terminal to be \
             asked, and offered a Preset, since a command run in the Agent's session, \
             Claude Code's ! included, counts as the Agent"
        } else {
            "confirm with --yes when not a person at a terminal, who is also offered a Preset"
        };
        return Err(format!("{REPO_FILE} not written: {why}"));
    }
    let names = repo_files::names(files);
    if ask(&diff, &format!("Write {names}?"))? {
        Ok(())
    } else {
        Err(format!("{names} not written"))
    }
}

impl Init {
    /// Whether this run asks its questions: only a person, and neither
    /// `--json` nor `--yes`, which each ask nothing.
    fn asks(&self, json: bool) -> bool {
        self.asks_if(json, human)
    }

    fn asks_if(&self, json: bool, human: impl FnOnce() -> bool) -> bool {
        !json && !self.yes && human()
    }
}

#[cfg(test)]
mod tests {
    use super::{Init, default_key, named};

    #[test]
    fn only_a_person_without_json_or_yes_is_asked() {
        let init = |yes| Init {
            key: None,
            name: None,
            yes,
        };
        assert!(init(false).asks_if(false, || true));
        assert!(!init(false).asks_if(true, || true), "--json is never asked");
        assert!(!init(true).asks_if(false, || true), "--yes is never asked");
        assert!(!init(false).asks_if(false, || false), "only a person");
    }

    #[test]
    fn the_suggested_key_is_short() {
        for (dir, key) in [
            ("task-management", Some("TM")),
            ("my_cool.app", Some("MCA")),
            ("myCoolApp", Some("MCA")),
            ("HTTPServer", Some("HTT")),
            ("oakoss", Some("OAK")),
            ("tm", Some("TM")),
            ("web3-app", Some("WA")),
            ("web3App", Some("WEB")),
            ("a-b-c-d-e-f-g-h-i-j-k-l", Some("ABCDEFGHIJ")),
            ("x", None),
            ("2fa-tool", None),
            ("---", None),
        ] {
            assert_eq!(default_key(dir).as_deref(), key, "{dir:?}");
        }
    }

    /// Answers each question with the next of `typed`, recording what was
    /// asked; `None` stands for end of input.
    fn scripted<'a>(
        typed: &'a [Option<&'a str>],
        asked: &'a mut Vec<String>,
    ) -> impl FnMut(&str) -> Result<Option<String>, String> + 'a {
        let mut typed = typed.iter();
        move |question| {
            asked.push(question.to_owned());
            Ok(typed.next().expect("asked too often").map(str::to_owned))
        }
    }

    #[test]
    fn enter_takes_the_suggestions() {
        let mut asked = Vec::new();
        let chosen = named(
            "task-management".into(),
            None,
            None,
            Some(scripted(&[Some(""), Some("")], &mut asked)),
        );
        assert_eq!(chosen, Ok(("TM".into(), "task-management".into())));
        assert_eq!(
            asked,
            ["Project key [TM]: ", "Project name [task-management]: "]
        );
    }

    #[test]
    fn a_refused_key_is_asked_again_with_the_reason() {
        let mut asked = Vec::new();
        let chosen = named(
            "task-management".into(),
            None,
            None,
            Some(scripted(
                &[Some("1x"), Some("y-2"), Some("ops"), Some("Ops tooling")],
                &mut asked,
            )),
        );
        assert_eq!(chosen, Ok(("OPS".into(), "Ops tooling".into())));
        assert_eq!(
            asked[1],
            "\"1X\" is not a Project key: a letter, then 1 to 9 letters or digits\nProject key [TM]: "
        );
        assert_eq!(
            asked[2],
            "\"Y-2\" is not a Project key: a letter, then 1 to 9 letters or digits\nProject key [TM]: ",
            "only the latest reason is shown"
        );

        let mut asked = Vec::new();
        let chosen = named(
            "2fa".into(),
            None,
            Some("Two".into()),
            Some(scripted(&[Some(""), Some("tf")], &mut asked)),
        );
        assert_eq!(chosen, Ok(("TF".into(), "Two".into())));
        assert_eq!(
            asked,
            ["Project key: ", "a Project key is needed\nProject key: "]
        );
    }

    #[test]
    fn flags_are_not_asked_again() {
        let mut asked = Vec::new();
        let chosen = named(
            "repo".into(),
            Some("tm".into()),
            Some("Task".into()),
            Some(scripted(&[], &mut asked)),
        );
        assert_eq!(chosen, Ok(("TM".into(), "Task".into())));
        assert_eq!(asked, Vec::<String>::new());

        let mut asked = Vec::new();
        let chosen = named(
            "repo".into(),
            Some("1x".into()),
            None,
            Some(scripted(&[], &mut asked)),
        );
        assert_eq!(
            chosen,
            Err("\"1X\" is not a Project key: a letter, then 1 to 9 letters or digits".into()),
            "a bad --key is refused, not asked again"
        );
        assert_eq!(asked, Vec::<String>::new());
    }

    #[test]
    fn end_of_input_stops_before_anything_is_written() {
        for typed in [&[None][..], &[Some(""), None]] {
            let mut asked = Vec::new();
            let chosen = named("repo".into(), None, None, Some(scripted(typed, &mut asked)));
            assert_eq!(
                chosen,
                Err("stopped at the prompt; nothing written".into()),
                "{typed:?}"
            );
        }
    }
}
