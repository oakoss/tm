//! `tm scheme edit`: a Scheme file changed in the person's editor, written
//! only on their yes to its diff and what `tm scheme check` reports for it.

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::json;
use tm_store::scheme_file::{self, SchemeFileError, Texts};
use tm_tui::{Composed, Draft, Unwritten};

use crate::error::CliError;
use crate::here::{self, Here};
use crate::output::Output;
use crate::{identity, instructions, prompt, scheme_check, views};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Layer {
    Repo,
    Workspace,
}

impl Layer {
    fn name(self) -> &'static str {
        match self {
            Layer::Repo => scheme_file::REPO_FILE,
            Layer::Workspace => scheme_file::WORKSPACE_FILE,
        }
    }

    fn slot(self, texts: &mut Texts) -> &mut (PathBuf, Option<String>) {
        match self {
            Layer::Repo => (texts.repo.as_mut()).expect("read with the repo's directory"),
            Layer::Workspace => &mut texts.workspace,
        }
    }
}

pub(crate) fn run(layer: Layer) -> Result<Output, CliError> {
    // Before the editor opens, so an Agent or a script never waits on one.
    at_terminal(prompt::human(), identity::agent_detected(identity::env))?;
    // Past a Scheme file that does not parse, since editing it is the repair.
    let (here, fault) = here::read_past_scheme()?;
    let editor = tm_tui::editor();
    let edited = edit(
        &here,
        (layer, fault.as_ref()),
        |draft| tm_tui::compose_with(&editor, draft),
        prompt::ask,
    );
    match edited {
        Ok(mut output) => {
            let mut warnings = here.warnings;
            warnings.append(&mut output.warnings);
            output.warnings = warnings;
            Ok(output)
        }
        Err(err) => Err(err.warned(here.warnings)),
    }
}

fn at_terminal(human: bool, agent: bool) -> Result<(), CliError> {
    if human {
        return Ok(());
    }
    let why = if agent {
        "an Agent previews a Scheme change with tm scheme check FILE; a person runs tm scheme \
         edit from their own terminal"
    } else {
        "tm scheme edit asks a person at a terminal; preview a changed file with tm scheme \
         check FILE"
    };
    Err(CliError::new("usage", why))
}

/// Edits `layer`'s file with `compose` and writes it when `confirm` says
/// yes to its diff and preview. `fault` is a Scheme file that does not parse.
fn edit(
    here: &Here,
    (layer, fault): (Layer, Option<&SchemeFileError>),
    compose: impl FnOnce(Draft<'_>) -> Result<Composed, Unwritten>,
    confirm: impl FnOnce(&str, &str) -> Result<bool, String>,
) -> Result<Output, CliError> {
    scheme_check::scoped(here)?;
    let before = scheme_file::read_texts(&here.workspace.dir, Some(&here.found.dir))?;
    let (path, was) = layer.slot(&mut before.clone()).clone();
    let name = layer.name();
    let file = path.display().to_string();
    let broken = match fault {
        Some(fault) if fault.path != path => {
            let flag = if fault.path == before.workspace.0 {
                " --workspace"
            } else {
                ""
            };
            return Err(CliError::new(
                "invalid_scheme",
                format!("{fault}; repair that file first with tm scheme edit{flag}"),
            )
            .with("path", fault.path.display().to_string()));
        }
        fault => fault,
    };
    views::editable(&path, here.snapshot.is_some(), false)
        .map_err(|why| CliError::new("not_written", why))?;
    let start = match &was {
        Some(was) => was.clone(),
        None => starter(layer, &here::mapping(&here.found, &here.cwd).1),
    };
    let draft = Draft {
        start: &start,
        suffix: "toml",
        noun: "Scheme",
    };
    let Composed { text, draft } =
        compose(draft).map_err(|unwritten| kept(&file, &unwritten.why, unwritten.kept))?;
    let keep = |why: &str| kept(&file, why, Some(draft.clone()));
    unchanged(&path, was.as_deref()).map_err(|why| keep(&why))?;
    if text == start {
        let mut output = Output::new(
            format!("{file} is unchanged; wrote nothing\n"),
            json!({ "file": file, "written": false }),
        );
        output.warnings = discard(&draft);
        return Ok(output);
    }
    // Read again, as Issues may have changed while the editor was open.
    let read = scheme_check::scoped(here).map_err(|err| keep(&err.message))?;
    let after = replaced(&before, layer, (&draft, Some(&text)));
    let judged = judged(here, (layer, broken), &before, after);
    let (preview, mut data) = scheme_check::preview(here, &read, &judged.before, &judged.after)
        .map_err(|err| keep(&err.message))?;
    let next = "previews without .config/tm/scheme.toml; writing leaves it failing: if this edit removed what it \
                needs, answer no and put that back, else repair it next with tm scheme edit";
    let shown = format!("{}{preview}", judged.lead(next));
    let diff = crate::diff::unified(name, was.as_deref(), &text);
    let yes = confirm(&format!("{diff}\n{shown}"), &format!("Write {file}?"))
        .map_err(|why| keep(&why))?;
    data["file"] = json!(file);
    data["written"] = json!(yes);
    if !yes {
        // Kept, so the person can change the edit and try again.
        let kept = draft.display().to_string();
        let text = format!("{file} not written; the edit is kept in {kept}\n");
        data["draft"] = json!(kept);
        return Ok(Output::new(text, data));
    }
    written(&path, was.as_deref(), &text).map_err(|why| keep(&why))?;
    crate::scheme_seen::seen(here, layer, was.as_deref());
    let mut output = Output::new(format!("wrote {file}\n"), data);
    output.warnings = discard(&draft);
    Ok(output)
}

/// What a Scheme file that does not exist yet opens with: comments only, so
/// saving it untouched is no change. `key` is the Project the directory maps
/// to, whose tables `tm scheme show` lists there.
fn starter(layer: Layer, key: &str) -> String {
    match layer {
        Layer::Repo => {
            format!(
                "# This repo's Scheme: each Project's tables go under [projects.KEY] and\n\
                 # merge over the Workspace's by id. tm scheme show lists what is defined now.\n\
                 #\n\
                 # [projects.{key}.fields.area]\n\
                 # type = \"number\"\n"
            )
        }
        Layer::Workspace => {
            "# This Workspace's Scheme: its tables merge over the built-in Scheme by\n\
             # id. tm scheme show lists what is defined now.\n\
             #\n\
             # [fields.area]\n\
             # type = \"number\"\n"
                .to_owned()
        }
    }
}

/// Removes the draft, or says why it stays.
fn discard(draft: &Path) -> Vec<String> {
    match fs::remove_file(draft) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            vec![format!(
                "the draft {} was not removed: {err}",
                draft.display()
            )]
        }
        _ => Vec::new(),
    }
}

/// `before` with `layer`'s file at `path` holding `text`, or absent. The
/// draft's path makes a fault name the line in the file the person edited.
pub(crate) fn replaced(before: &Texts, layer: Layer, (path, text): (&Path, Option<&str>)) -> Texts {
    let mut after = before.clone();
    *layer.slot(&mut after) = (path.to_path_buf(), text.map(str::to_owned));
    after
}

/// What a change is compared with while a live file is broken.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Baseline {
    /// The Scheme without this layer's file.
    Without(Layer),
    BuiltIn,
}

impl Baseline {
    fn text(self) -> String {
        match self {
            Self::Without(layer) => format!("the Scheme without {}", layer.name()),
            Self::BuiltIn => "the built-in Scheme".to_owned(),
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Without(_) => "without_it",
            Self::BuiltIn => "built_in",
        }
    }
}

/// The two Schemes a change is judged between, and why they are not the files
/// as they stand when one of those is broken.
pub(crate) struct Judged {
    pub(crate) before: Texts,
    pub(crate) after: Texts,
    /// The fault in a live file, which `before` is without, and what is left.
    pub(crate) broken: Option<(SchemeFileError, Baseline)>,
    /// The repo file's own fault, both sides being without it.
    pub(crate) next: Option<SchemeFileError>,
}

impl Judged {
    /// The lines that go before what the change does; `next` says what is
    /// done about a repo file left out.
    pub(crate) fn lead(&self, next: &str) -> String {
        let mut lead = String::new();
        if let Some(fault) = &self.next {
            let _ = writeln!(lead, "{fault}\nso this {next}");
        }
        if let Some((fault, against)) = &self.broken {
            let against = against.text();
            let _ = writeln!(lead, "{fault}\nso this compares with {against}:");
        }
        lead
    }
}

/// `after` against `before`. `broken` is the fault in `layer`'s live file when
/// it has one: that file then has no Scheme to compare with, so the baseline
/// is the Scheme without it, or the built-in Scheme when the other layer does
/// not resolve without it.
pub(crate) fn judged(
    here: &Here,
    (layer, broken): (Layer, Option<&SchemeFileError>),
    before: &Texts,
    after: Texts,
) -> Judged {
    let mut judged = Judged {
        before: before.clone(),
        after,
        broken: None,
        next: None,
    };
    let Some(fault) = broken else {
        return judged;
    };
    let (mapped, _) = here::mapping(&here.found, &here.cwd);
    let without = replaced(before, layer, (&fault.path, None));
    if without.resolve_all(&mapped).is_ok() {
        judged.before = without;
        judged.broken = Some((fault.clone(), Baseline::Without(layer)));
        return judged;
    }
    judged.before = bare(before);
    judged.broken = Some((fault.clone(), Baseline::BuiltIn));
    // Only a repo file that fails without this layer too may fail for its own
    // sake; one that resolved without it is broken by this change. A repo
    // repair never leaves the Workspace's out: it is refused while that fails.
    if matches!(layer, Layer::Workspace)
        && let Err(other) = judged.after.resolve_all(&mapped)
        && other.path != judged.after.workspace.0
    {
        judged.after = replaced(&judged.after, Layer::Repo, (&other.path, None));
        judged.next = Some(other);
    }
    judged
}

/// `texts` with neither layer: the built-in Scheme.
fn bare(texts: &Texts) -> Texts {
    Texts {
        workspace: (texts.workspace.0.clone(), None),
        repo: (texts.repo.as_ref()).map(|(path, _)| (path.clone(), None)),
    }
}

/// Whether `path` still holds `was`, which the editor opened.
fn unchanged(path: &Path, was: Option<&str>) -> Result<(), String> {
    let file = path.display().to_string();
    let now = match fs::read_to_string(path) {
        Ok(now) => Some(now),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(format!("{file}: {err}")),
    };
    if now.as_deref() == was {
        Ok(())
    } else {
        Err(format!("{file} changed while it was open"))
    }
}

/// Writes `text` to `path` unless it no longer holds `was`.
fn written(path: &Path, was: Option<&str>, text: &str) -> Result<(), String> {
    let file = path.display().to_string();
    unchanged(path, was)?;
    views::writable(path, &file)?;
    if was.is_none()
        && let Some(dir) = path.parent()
    {
        fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    }
    instructions::write(path, text, was.is_none())
        .map_err(|err| format!("writing {file} failed: {err}"))
}

/// `file` not written for `why`, naming the draft that keeps the edit.
fn kept(file: &str, why: &str, draft: Option<PathBuf>) -> CliError {
    let message = match &draft {
        Some(draft) => format!(
            "{why}; {file} not written, and the edit is kept in {}",
            draft.display()
        ),
        None => format!("{why}; {file} not written"),
    };
    let err = CliError::new("not_written", message).with("file", file);
    match draft {
        Some(draft) => err.with("draft", draft.display().to_string()),
        None => err,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::here::{fixture, fixture_scheme, open_at};

    const AREA: &str = "[fields.area]\ntype = \"number\"\n";

    fn editing(text: &'static str) -> impl FnOnce(Draft<'_>) -> Result<Composed, Unwritten> {
        move |draft| {
            let editor = format!("printf '%s' '{text}' >");
            tm_tui::compose_with(&editor, draft)
        }
    }

    fn refused(edited: Result<Output, CliError>) -> CliError {
        match edited {
            Ok(output) => panic!("written: {}", output.text),
            Err(err) => err,
        }
    }

    fn workspace_file(at: &crate::here::Place) -> PathBuf {
        open_at(at).unwrap().workspace.dir.join("scheme.toml")
    }

    #[test]
    fn a_yes_writes_the_edit_after_showing_its_diff_and_preview() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let book = here.workspace.dir.join("schemes-seen.json");
        let other = here.workspace.dir.display().to_string();
        let seeded = serde_json::json!({
            &other: { "workspace": null, "repo": "its own" },
            "/no/such/checkout": { "workspace": null, "repo": null },
        });
        fs::write(&book, seeded.to_string()).unwrap();
        let mut shown = String::new();
        let output = edit(&here, (Layer::Workspace, None), editing(AREA), |text, _| {
            shown = text.to_owned();
            Ok(true)
        })
        .unwrap();
        assert!(shown.contains("+++ b/scheme.toml\n"), "{shown}");
        assert!(shown.contains("+type = \"number\""), "{shown}");
        assert!(shown.contains("TM: no Issue changes"), "{shown}");
        assert_eq!(fs::read_to_string(workspace_file(&at)).unwrap(), AREA);
        assert!(output.text.starts_with("wrote "), "{}", output.text);
        assert_eq!(output.data["written"], true);
        assert_eq!(output.data["projects"][0]["project"], "TM");
        let book: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(book).unwrap()).unwrap();
        let dir = here.found.dir.display().to_string();
        assert_eq!(book[&dir]["workspace"], AREA, "{book}");
        assert_eq!(book[&other]["workspace"], serde_json::Value::Null, "{book}");
        assert_eq!(book[&other]["repo"], "its own", "{book}");
        assert_eq!(book["/no/such/checkout"], serde_json::Value::Null, "{book}");
    }

    #[test]
    fn a_no_writes_nothing_and_keeps_the_edit() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let output = edit(&here, (Layer::Workspace, None), editing(AREA), |_, _| {
            Ok(false)
        })
        .unwrap();
        let draft = PathBuf::from(output.data["draft"].as_str().unwrap());
        assert!(
            output.text.ends_with(&format!(
                "not written; the edit is kept in {}\n",
                draft.display()
            )),
            "{}",
            output.text
        );
        assert_eq!(output.data["written"], false);
        assert!(!workspace_file(&at).exists());
        assert_eq!(fs::read_to_string(&draft).unwrap(), AREA);
        fs::remove_file(draft).unwrap();
    }

    #[test]
    fn a_draft_that_cannot_be_removed_is_warned_of() {
        let dir = std::env::temp_dir().join(format!("tm-draft-dir-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        let warnings = discard(&dir);
        fs::remove_dir(&dir).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with(&format!("the draft {} was not removed: ", dir.display())),
            "{warnings:?}"
        );
        assert_eq!(discard(&dir), Vec::<String>::new());
    }

    /// An editor whose draft becomes a directory, which cannot be removed
    /// as a file.
    fn stuck(text: &'static str) -> impl FnOnce(Draft<'_>) -> Result<Composed, Unwritten> {
        move |draft| {
            let composed = editing(text)(draft)?;
            fs::remove_file(&composed.draft).unwrap();
            fs::create_dir(&composed.draft).unwrap();
            Ok(composed)
        }
    }

    #[test]
    fn a_draft_left_behind_is_warned_of_after_a_write_or_an_unchanged_save() {
        for (preset, answer) in [(None, true), (Some(AREA), false)] {
            let at = fixture();
            if let Some(text) = preset {
                fixture_scheme(&at, text);
            }
            let here = here::read_at(&at).unwrap();
            let output = edit(&here, (Layer::Workspace, None), stuck(AREA), |_, _| {
                Ok(answer)
            })
            .unwrap();
            assert_eq!(output.warnings.len(), 1, "{:?}", output.warnings);
            let warning = &output.warnings[0];
            assert!(warning.starts_with("the draft "), "{warning}");
            assert!(warning.contains(" was not removed: "), "{warning}");
            let dir = warning["the draft ".len()..]
                .split(" was not removed")
                .next()
                .unwrap();
            fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    fn a_prompt_that_cannot_be_read_keeps_the_edit() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            editing(AREA),
            |_, _| Err("cannot read the answer".to_owned()),
        ));
        assert_eq!(err.code, "not_written");
        let draft = PathBuf::from(err.details["draft"].as_str().unwrap());
        assert_eq!(fs::read_to_string(&draft).unwrap(), AREA);
        assert!(!workspace_file(&at).exists());
        fs::remove_file(draft).unwrap();
    }

    #[test]
    fn a_blank_save_writes_nothing() {
        let at = fixture();
        fixture_scheme(&at, AREA);
        let here = here::read_at(&at).unwrap();
        let blank = |draft: Draft<'_>| tm_tui::compose_with("printf '' >", draft);
        let err = refused(edit(&here, (Layer::Workspace, None), blank, |_, _| {
            panic!("asked about a blank save")
        }));
        assert_eq!(err.code, "not_written");
        assert!(
            err.message.starts_with("the Scheme was empty; "),
            "{}",
            err.message
        );
        assert_eq!(fs::read_to_string(workspace_file(&at)).unwrap(), AREA);
    }

    #[test]
    fn a_repo_edit_moves_this_directorys_record_only_from_the_old_text() {
        const OLD: &str = "[projects.TM.fields.size]\ntype = \"number\"\n";
        const NEW: &str = "[projects.TM.fields.area]\ntype = \"number\"\n";
        for (held, kept) in [(OLD, None), ("older", Some("older"))] {
            let at = fixture();
            let file = at.cwd.join(scheme_file::REPO_FILE);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, OLD).unwrap();
            let here = here::read_at(&at).unwrap();
            let dir = here.found.dir.display().to_string();
            let book = here.workspace.dir.join("schemes-seen.json");
            let seeded = serde_json::json!({ &dir: { "workspace": "its own", "repo": held } });
            fs::write(&book, seeded.to_string()).unwrap();
            edit(&here, (Layer::Repo, None), editing(NEW), |_, _| Ok(true)).unwrap();
            let book: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(book).unwrap()).unwrap();
            assert_eq!(book[&dir]["repo"], kept.unwrap_or(NEW), "{held}: {book}");
            assert_eq!(book[&dir]["workspace"], "its own", "{held}: {book}");
        }
    }

    #[test]
    fn a_workspace_edit_moves_this_directorys_record_only_from_the_old_text() {
        const OLD: &str = "[fields.size]\ntype = \"number\"\n";
        for (held, kept) in [(OLD, None), ("older", Some("older"))] {
            let at = fixture();
            fixture_scheme(&at, OLD);
            let here = here::read_at(&at).unwrap();
            let dir = here.found.dir.display().to_string();
            let other = here.workspace.dir.display().to_string();
            let book = here.workspace.dir.join("schemes-seen.json");
            let seeded = serde_json::json!({
                &dir: { "workspace": held, "repo": "not yet told" },
                &other: { "workspace": OLD, "repo": null },
            });
            fs::write(&book, seeded.to_string()).unwrap();
            edit(&here, (Layer::Workspace, None), editing(AREA), |_, _| {
                Ok(true)
            })
            .unwrap();
            let book: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(book).unwrap()).unwrap();
            assert_eq!(
                book[&dir]["workspace"],
                kept.unwrap_or(AREA),
                "{held}: {book}"
            );
            assert_eq!(book[&dir]["repo"], "not yet told", "{held}: {book}");
            assert_eq!(book[&other]["workspace"], OLD, "{held}: {book}");
        }
    }

    #[test]
    fn a_new_repo_file_is_written_with_its_directory() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let text = "[projects.TM.fields.area]\ntype = \"number\"\n";
        edit(&here, (Layer::Repo, None), editing(text), |_, _| Ok(true)).unwrap();
        let path = at.cwd.join(scheme_file::REPO_FILE);
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn a_starter_is_comments_naming_the_directorys_project() {
        let repo = starter(Layer::Repo, "XY");
        assert!(repo.contains("# [projects.XY.fields.area]\n"), "{repo}");
        for text in [repo, starter(Layer::Workspace, "XY")] {
            assert!(text.lines().all(|line| line.starts_with('#')), "{text}");
        }
    }

    #[test]
    fn a_directory_mapped_to_another_project_starts_on_that_project() {
        let mut at = fixture();
        let mut writer = open_at(&at).unwrap();
        (writer
            .store
            .create_project(&tm_core::Actor::human("jace"), "WEB", "Web"))
        .unwrap();
        drop(writer);
        let file = at.cwd.join(".config/tm.toml");
        let mapped = fs::read_to_string(&file).unwrap()
            + "\n[[paths]]\nprefix = \"web\"\nproject = \"WEB\"\n";
        fs::write(&file, mapped).unwrap();
        at.cwd = at.cwd.join("web");
        fs::create_dir(&at.cwd).unwrap();
        let here = here::read_at(&at).unwrap();
        let mut started = String::new();
        edit(
            &here,
            (Layer::Repo, None),
            |draft| {
                started = draft.start.to_owned();
                tm_tui::compose_with("true", draft)
            },
            |_, _| panic!("asked about an untouched starter"),
        )
        .unwrap();
        assert!(
            started.contains("# [projects.WEB.fields.area]\n"),
            "{started}"
        );
    }

    #[test]
    fn an_untouched_save_of_a_file_changed_meanwhile_is_refused() {
        let at = fixture();
        fixture_scheme(&at, AREA);
        let here = here::read_at(&at).unwrap();
        let path = workspace_file(&at);
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            |draft| {
                fs::write(&path, "# by another hand\n").unwrap();
                tm_tui::compose_with("true", draft)
            },
            |_, _| panic!("asked about an untouched save"),
        ));
        assert!(
            err.message.contains("changed while it was open"),
            "{}",
            err.message
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "# by another hand\n");
        fs::remove_file(err.details["draft"].as_str().unwrap()).unwrap();
    }

    #[test]
    fn a_new_file_opens_on_its_starter_and_quitting_writes_nothing() {
        for (layer, table) in [
            (Layer::Repo, "# [projects.TM.fields.area]\n"),
            (Layer::Workspace, "# [fields.area]\n"),
        ] {
            let at = fixture();
            let here = here::read_at(&at).unwrap();
            let mut started = String::new();
            let output = edit(
                &here,
                (layer, None),
                |draft| {
                    started = draft.start.to_owned();
                    tm_tui::compose_with("true", draft)
                },
                |_, _| panic!("asked about an untouched starter"),
            )
            .unwrap();
            assert!(started.contains(table), "{layer:?}: {started}");
            assert!(output.text.ends_with("is unchanged; wrote nothing\n"));
            assert_eq!(output.data["written"], false);
            assert!(!at.cwd.join(scheme_file::REPO_FILE).exists());
            assert!(!workspace_file(&at).exists());
        }
    }

    #[test]
    fn each_starters_example_resolves_once_uncommented() {
        for layer in [Layer::Repo, Layer::Workspace] {
            let at = fixture();
            let here = here::read_at(&at).unwrap();
            let uncomment = |draft: Draft<'_>| {
                let text: String = (draft.start.lines())
                    .map(|line| {
                        line.strip_prefix("# [")
                            .map_or(line.to_owned(), |rest| format!("[{rest}"))
                    })
                    .map(|line| {
                        line.strip_prefix("# type")
                            .map_or(line.clone(), |rest| format!("type{rest}"))
                    })
                    .map(|line| line + "\n")
                    .collect();
                let saved = at.cwd.join("saved.toml");
                fs::write(&saved, text).unwrap();
                tm_tui::compose_with(&format!("cp '{}'", saved.display()), draft)
            };
            let mut shown = String::new();
            edit(&here, (layer, None), uncomment, |text, _| {
                shown = text.to_owned();
                Ok(true)
            })
            .unwrap();
            assert!(shown.contains("+type = \"number\""), "{layer:?}: {shown}");
            assert!(shown.contains("TM: no Issue changes"), "{layer:?}: {shown}");
        }
    }

    #[test]
    fn an_unchanged_save_asks_nothing() {
        let at = fixture();
        fixture_scheme(&at, AREA);
        let here = here::read_at(&at).unwrap();
        let output = edit(&here, (Layer::Workspace, None), editing(AREA), |_, _| {
            panic!("asked about an unchanged file")
        })
        .unwrap();
        assert!(output.text.ends_with("is unchanged; wrote nothing\n"));
        assert_eq!(output.data["written"], false);
    }

    #[test]
    fn a_scheme_that_does_not_parse_is_refused_at_its_line_and_kept() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            editing("[fields.area]\ntype = \"nope\"\n"),
            |_, _| panic!("asked about a Scheme that does not parse"),
        ));
        let draft = PathBuf::from(err.details["draft"].as_str().unwrap());
        assert!(
            err.message.starts_with(&format!("{}:2: ", draft.display())),
            "{}",
            err.message
        );
        assert!(!workspace_file(&at).exists());
        assert_eq!(
            fs::read_to_string(&draft).unwrap(),
            "[fields.area]\ntype = \"nope\"\n"
        );
        fs::remove_file(draft).unwrap();
    }

    #[test]
    fn a_file_changed_while_open_is_refused_and_the_edit_kept() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let path = workspace_file(&at);
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            editing(AREA),
            |_, _| {
                fs::write(&path, "# by another hand\n").unwrap();
                Ok(true)
            },
        ));
        assert!(
            err.message.contains("changed while it was open"),
            "{}",
            err.message
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "# by another hand\n");
        let draft = PathBuf::from(err.details["draft"].as_str().unwrap());
        assert_eq!(fs::read_to_string(&draft).unwrap(), AREA);
        fs::remove_file(draft).unwrap();
    }

    #[test]
    fn a_file_changed_while_the_editor_was_open_is_refused_before_asking() {
        let at = fixture();
        let here = here::read_at(&at).unwrap();
        let path = workspace_file(&at);
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            |draft| {
                fs::write(&path, "# by another hand\n").unwrap();
                editing(AREA)(draft)
            },
            |_, _| panic!("asked about a file that changed"),
        ));
        assert!(
            err.message.contains("changed while it was open"),
            "{}",
            err.message
        );
        fs::remove_file(err.details["draft"].as_str().unwrap()).unwrap();
    }

    #[test]
    fn the_preview_counts_issues_written_while_the_editor_was_open() {
        let at = fixture();
        fixture_scheme(&at, &here::gated_scheme(["", "", ""]));
        let here = here::read_at(&at).unwrap();
        let gated = here::gated_scheme(["\"area\"", "", ""]);
        let mut shown = String::new();
        let output = edit(
            &here,
            (Layer::Workspace, None),
            |draft| {
                let mut other = open_at(&at).unwrap();
                let project = other.project().unwrap();
                let jace = tm_core::Actor::human("jace");
                (other.store.create_issue(&jace, project, "chore", "alpha")).unwrap();
                let editor = format!("printf '%s' '{gated}' >");
                tm_tui::compose_with(&editor, draft)
            },
            |text, _| {
                shown = text.to_owned();
                Ok(false)
            },
        )
        .unwrap();
        fs::remove_file(output.data["draft"].as_str().unwrap()).unwrap();
        assert!(
            shown.contains("TM: makes 1 Issue non-conforming"),
            "{shown}"
        );
    }

    #[test]
    fn a_read_only_snapshot_is_not_edited() {
        let at = fixture();
        let mut here = here::read_at(&at).unwrap();
        here.snapshot = Some("read from the Snapshot".to_owned());
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            |_| panic!("opened an editor in a Snapshot"),
            |_, _| panic!("asked in a Snapshot"),
        ));
        assert!(
            err.message.contains("read-only Snapshot"),
            "{}",
            err.message
        );
    }

    const BROKEN: &str = "[fields.area]\ntype = \"nope\"\n";

    #[test]
    fn a_scheme_file_that_does_not_parse_is_repaired_against_the_scheme_without_it() {
        let at = fixture();
        fixture_scheme(&at, BROKEN);
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let mut shown = String::new();
        let output = edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            |draft| {
                assert_eq!(draft.start, BROKEN);
                editing(AREA)(draft)
            },
            |text, _| {
                shown = text.to_owned();
                Ok(true)
            },
        )
        .unwrap();
        let path = workspace_file(&at);
        assert!(
            shown.contains(&format!("\n{}:2: ", path.display())),
            "{shown}"
        );
        assert!(
            shown.contains("\nso this compares with the Scheme without scheme.toml:\nTM: "),
            "{shown}"
        );
        assert!(shown.starts_with("--- a/scheme.toml\n"), "{shown}");
        assert_eq!(fs::read_to_string(&path).unwrap(), AREA, "{}", output.text);
    }

    /// The repo file with TM's default Workflow, todo requiring `field`.
    fn repo_todo_requires(at: &crate::here::Place, field: &str) {
        let repo_file = at.cwd.join(scheme_file::REPO_FILE);
        fs::create_dir_all(repo_file.parent().unwrap()).unwrap();
        let statuses = [
            ("triage", "triage", String::new()),
            ("todo", "todo", format!("\"{field}\"")),
            ("in_progress", "active", String::new()),
            ("in_review", "active", String::new()),
            ("done", "done", String::new()),
            ("cancelled", "cancelled", String::new()),
        ]
        .map(|(id, category, requires)| {
            format!("  {{ id = \"{id}\", category = \"{category}\", requires = [{requires}] }},\n")
        })
        .concat();
        let workflow = format!(
            "[projects.TM.workflows.default]\nstart = \"todo\"\nstatuses = [\n{statuses}]\n"
        );
        fs::write(&repo_file, workflow).unwrap();
    }

    #[test]
    fn a_repair_keeps_the_other_layer_in_its_baseline() {
        let at = fixture();
        let mut writer = open_at(&at).unwrap();
        let project = writer.project().unwrap();
        let jace = tm_core::Actor::human("jace");
        (writer.store.create_issue(&jace, project, "task", "alpha")).unwrap();
        drop(writer);
        repo_todo_requires(&at, "priority");
        fixture_scheme(&at, BROKEN);
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let mut shown = String::new();
        let output = edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            editing(AREA),
            |text, _| {
                shown = text.to_owned();
                Ok(false)
            },
        )
        .unwrap();
        fs::remove_file(output.data["draft"].as_str().unwrap()).unwrap();
        // Against the built-in Scheme, the repo's todo requirement would read
        // as this edit's.
        assert!(
            shown.contains(
                "\nso this compares with the Scheme without scheme.toml:\nTM: no Issue changes\n"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_repair_that_still_does_not_parse_is_refused_at_the_drafts_line() {
        let at = fixture();
        fixture_scheme(&at, BROKEN);
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            editing("[fields.area]\ntype = \"still\"\n"),
            |_, _| panic!("asked about a repair that does not parse"),
        ));
        assert_eq!(err.code, "not_written");
        let draft = PathBuf::from(err.details["draft"].as_str().unwrap());
        assert!(
            err.message.starts_with(&format!("{}:2: ", draft.display())),
            "{}",
            err.message
        );
        let path = here.workspace.dir.join(scheme_file::WORKSPACE_FILE);
        assert_eq!(fs::read_to_string(path).unwrap(), BROKEN);
        fs::remove_file(draft).unwrap();
    }

    #[test]
    fn a_workspace_file_the_repo_file_needs_is_repaired_against_the_built_in_scheme() {
        let at = fixture();
        let owner = "[fields.owner]\ntype = \"text\"\n";
        fixture_scheme(&at, &format!("{owner}{BROKEN}"));
        repo_todo_requires(&at, "owner");
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let mut shown = String::new();
        let repaired: &'static str = "[fields.owner]\ntype = \"text\"\n";
        edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            editing(repaired),
            |text, _| {
                shown = text.to_owned();
                Ok(true)
            },
        )
        .unwrap();
        assert!(
            shown.contains("\nso this compares with the built-in Scheme:\nTM: "),
            "{shown}"
        );
        assert_eq!(fs::read_to_string(workspace_file(&at)).unwrap(), repaired);
    }

    #[test]
    fn two_broken_files_are_repaired_one_then_the_other() {
        let at = fixture();
        fixture_scheme(&at, BROKEN);
        let repo_file = at.cwd.join(scheme_file::REPO_FILE);
        fs::create_dir_all(repo_file.parent().unwrap()).unwrap();
        fs::write(&repo_file, "[projects.TM.fields.size]\ntype = \"nope\"\n").unwrap();
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let mut shown = String::new();
        edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            editing(AREA),
            |text, _| {
                shown = text.to_owned();
                Ok(true)
            },
        )
        .unwrap();
        assert!(shown.contains("/.config/tm/scheme.toml:2: "), "{shown}");
        let next = "\nso this previews without .config/tm/scheme.toml; writing leaves it failing: if this edit removed what it needs, answer no and put that back, else repair it next with tm scheme edit\n";
        assert!(shown.contains(next), "{shown}");
        let workspace = here.workspace.dir.join(scheme_file::WORKSPACE_FILE);
        assert_eq!(fs::read_to_string(workspace).unwrap(), AREA);

        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        assert!(
            fault
                .as_ref()
                .unwrap()
                .path
                .ends_with(scheme_file::REPO_FILE)
        );
        let repaired = "[projects.TM.fields.size]\ntype = \"number\"\n";
        edit(
            &here,
            (Layer::Repo, fault.as_ref()),
            editing(repaired),
            |_, _| Ok(true),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&repo_file).unwrap(), repaired);
    }

    #[test]
    fn a_repair_dropping_what_the_repo_file_needs_shows_its_failure_before_asking() {
        let at = fixture();
        fixture_scheme(&at, &format!("[fields.owner]\ntype = \"text\"\n{BROKEN}"));
        repo_todo_requires(&at, "owner");
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let mut shown = String::new();
        let output = edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            editing(AREA),
            |text, _| {
                shown = text.to_owned();
                Ok(false)
            },
        )
        .unwrap();
        fs::remove_file(output.data["draft"].as_str().unwrap()).unwrap();
        assert!(shown.contains("requires field owner"), "{shown}");
        assert!(shown.contains("put that back"), "{shown}");
    }

    #[test]
    fn a_workspace_edit_that_breaks_the_repo_file_is_refused() {
        let at = fixture();
        fixture_scheme(&at, "[fields.owner]\ntype = \"text\"\n");
        repo_todo_requires(&at, "owner");
        let here = here::read_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Workspace, None),
            editing(AREA),
            |_, _| panic!("asked about an edit that breaks the repo file"),
        ));
        assert_eq!(err.code, "not_written");
        fs::remove_file(err.details["draft"].as_str().unwrap()).unwrap();
    }

    #[test]
    fn a_repair_that_breaks_a_repo_file_working_without_it_is_refused() {
        let at = fixture();
        fixture_scheme(&at, BROKEN);
        let repo_file = at.cwd.join(scheme_file::REPO_FILE);
        fs::create_dir_all(repo_file.parent().unwrap()).unwrap();
        let chore = "[projects.TM.types.chore]\nworkflow = \"default\"\nparents = [\"epic\"]\n";
        fs::write(&repo_file, chore).unwrap();
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            editing("[remove]\ntypes = [\"epic\"]\n"),
            |_, _| panic!("asked about a repair that breaks a working repo file"),
        ));
        assert_eq!(err.code, "not_written");
        assert!(
            err.message.contains("/.config/tm/scheme.toml:"),
            "{}",
            err.message
        );
        fs::remove_file(err.details["draft"].as_str().unwrap()).unwrap();
    }

    #[test]
    fn a_broken_file_other_than_the_one_edited_is_named_for_repair_first() {
        let at = fixture();
        fixture_scheme(&at, BROKEN);
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Repo, fault.as_ref()),
            |_| panic!("opened the repo file while the Workspace's does not parse"),
            |_, _| panic!("asked"),
        ));
        assert!(
            err.message
                .ends_with("; repair that file first with tm scheme edit --workspace"),
            "{}",
            err.message
        );

        let at = fixture();
        let repo_file = at.cwd.join(scheme_file::REPO_FILE);
        fs::create_dir_all(repo_file.parent().unwrap()).unwrap();
        fs::write(repo_file, "[projects.TM.fields.area]\ntype = \"nope\"\n").unwrap();
        let (here, fault) = here::read_past_scheme_at(&at).unwrap();
        let err = refused(edit(
            &here,
            (Layer::Workspace, fault.as_ref()),
            |_| panic!("opened the Workspace file while the repo's does not parse"),
            |_, _| panic!("asked"),
        ));
        assert!(
            err.message
                .ends_with("; repair that file first with tm scheme edit"),
            "{}",
            err.message
        );
    }

    #[test]
    fn only_a_person_at_a_terminal_is_let_in() {
        assert!(at_terminal(true, false).is_ok());
        let agent = at_terminal(false, true).unwrap_err();
        assert!(
            agent.message.contains("tm scheme check FILE"),
            "{}",
            agent.message
        );
        assert!(agent.message.contains("an Agent"), "{}", agent.message);
        let piped = at_terminal(false, false).unwrap_err();
        assert!(
            piped.message.contains("a person at a terminal"),
            "{}",
            piped.message
        );
    }
}
