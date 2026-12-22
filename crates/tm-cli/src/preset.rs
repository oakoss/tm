//! The Presets `tm init` offers: a Scheme and Views written as config, so
//! everything they set stays editable (design.md, Setup wizard).

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use tm_store::scheme_file::{REPO_FILE as SCHEME_FILE, Texts, read_texts};
use tm_store::view::{Column, Layout, View};
use tm_tui::ViewEdit;

use crate::error::CliError;
use crate::here::{self, Here};
use crate::init::refused;
use crate::prompt::{Prompt, stopped};
use crate::repo_files::{self, NewFile, failed, io_failed};
use crate::scheme_edit::Layer;
use crate::{diff, instructions, scheme_check, scheme_seen, views};

pub(crate) struct Preset {
    pub(crate) name: &'static str,
    about: &'static str,
    /// The repo's Scheme file, its tables under `projects.KEY`.
    scheme: &'static str,
    /// Each View's name, filter and Statuses, which make it a Board.
    views: &'static [(&'static str, &'static str, &'static [&'static str])],
}

static ALL: [Preset; 2] = [
    Preset {
        name: "Minimal",
        about: "Epic, Task and Bug; Todo, In Progress, Done and Cancelled",
        scheme: include_str!("presets/minimal.toml"),
        views: &[],
    },
    Preset {
        name: "Jira-style",
        about: "Story and Sub-task too, a Backlog and In Review, and moves one step at a time",
        scheme: include_str!("presets/jira.toml"),
        views: &[
            ("Board", "", &["todo", "in_progress", "in_review", "done"]),
            ("Backlog", "category:triage", &[]),
        ],
    },
];

impl Preset {
    /// The repo's Scheme file for the Project with `key`.
    pub(crate) fn scheme(&self, key: &str) -> String {
        self.scheme
            .replace("[projects.KEY.", &format!("[projects.{key}."))
    }

    /// `texts` with it as the Scheme file of the repo mapping `key`.
    pub(crate) fn applied(&self, texts: &Texts, key: &str) -> Texts {
        let mut after = texts.clone();
        if let Some((_, text)) = &mut after.repo {
            *text = Some(self.scheme(key));
        }
        after
    }

    /// Its Views, showing in Project `only`, or in whichever the directory
    /// maps to.
    pub(crate) fn views(&self, only: Option<&str>) -> Vec<View> {
        (self.views.iter())
            .map(|&(name, filter, statuses)| View {
                name: name.to_owned(),
                filter: filter.to_owned(),
                layout: if statuses.is_empty() {
                    Layout::List
                } else {
                    Layout::Board
                },
                project: only.map(str::to_owned),
                columns: (statuses.iter())
                    .map(|&status| Column {
                        status: status.to_owned(),
                        filter: String::new(),
                    })
                    .collect(),
                swimlanes: None,
            })
            .collect()
    }
}

/// The Presets a repo can take, and a line on each that its Workspace's
/// Scheme file rules out.
pub(crate) struct Choices {
    fit: Vec<&'static Preset>,
    unfit: String,
}

impl Choices {
    /// Those that resolve over `texts` as the Scheme file for `key`, one of
    /// the `mapped` Projects.
    pub(crate) fn over(texts: &Texts, mapped: &[&str], key: &str) -> Self {
        let mut choices = Self {
            fit: Vec::new(),
            unfit: String::new(),
        };
        for preset in &ALL {
            match preset.applied(texts, key).resolve_all(mapped) {
                Ok(_) => choices.fit.push(preset),
                Err(why) => {
                    let _ = writeln!(
                        choices.unfit,
                        "The {} Preset is left out, as this Workspace's Scheme file does not \
                         fit it: {}",
                        preset.name, why.message
                    );
                }
            }
        }
        choices
    }
}

/// Asks which of `choices` to install, by its number or name, until one is
/// given or Enter `keeps` what there is.
pub(crate) fn choose(
    choices: &Choices,
    keeps: &str,
    prompt: &mut impl Prompt,
) -> Result<Option<&'static Preset>, String> {
    let mut question = "Presets, each written as config you can edit:\n".to_owned();
    for (at, preset) in choices.fit.iter().enumerate() {
        let _ = writeln!(question, "  {}  {}: {}", at + 1, preset.name, preset.about);
    }
    question.push_str(&choices.unfit);
    let _ = write!(question, "Preset (Enter {keeps}): ");
    let mut asking = question.clone();
    loop {
        let typed = prompt(&asking)?.ok_or_else(stopped)?;
        if typed.is_empty() {
            return Ok(None);
        }
        let chosen = choices.fit.iter().enumerate().find(|(at, preset)| {
            typed == (at + 1).to_string() || preset.name.eq_ignore_ascii_case(&typed)
        });
        match chosen {
            Some((_, preset)) => return Ok(Some(preset)),
            None => asking = format!("{typed:?} is not a Preset\n{question}"),
        }
    }
}

/// What offering a Preset to a mapped repo came to: a line to print, if
/// any, and the files written, to commit.
#[derive(Default)]
pub(crate) struct Offered {
    pub(crate) text: String,
    pub(crate) wrote: Vec<String>,
}

/// The Scheme file of the repo `here` is, as git names it from `root`.
pub(crate) fn scheme_name(here: &Here, root: &Path) -> Result<String, String> {
    from_root(root, &here.found.dir.join(SCHEME_FILE))
}

/// Offers a Preset to the repo `here` is, which has no Scheme file yet, with
/// what it would do to its Issues, and writes it as `scheme_name` on a yes.
pub(crate) fn offer(
    here: &Here,
    (root, scheme_name): (&Path, String),
    prompt: &mut impl Prompt,
    confirm: impl FnOnce(&str, &str) -> Result<bool, String>,
) -> Result<Offered, CliError> {
    let before = read_texts(&here.workspace.dir, Some(&here.found.dir))?;
    let repo_file = &here.found.path;
    let name = from_root(root, repo_file).map_err(refused)?;
    let read_repo_file = || {
        fs::read_to_string(repo_file).map_err(|err| io_failed(repo_file, failed(repo_file, &err)))
    };
    let was = read_repo_file()?;
    let (mapped, key) = here::mapping(&here.found, &here.cwd);
    let choices = Choices::over(&before, &mapped, &key);
    if choices.fit.is_empty() {
        return Ok(Offered {
            text: choices.unfit,
            ..Offered::default()
        });
    }
    let keeps = format!("to keep the types and Statuses {key} has");
    let Some(preset) = choose(&choices, &keeps, prompt).map_err(refused)? else {
        return Ok(Offered::default());
    };
    let scheme = NewFile {
        name: scheme_name,
        text: preset.scheme(&key),
    };
    let read = scheme_check::scoped(here)?;
    let after = preset.applied(&before, &key);
    let (effect, _) = scheme_check::preview(here, &read, &before, &after)?;
    let only = (!here.found.file.paths.is_empty()).then_some(key.as_str());
    let (text, left_out) = with_views(&was, preset.views(only), |text, edit| {
        views::writable(repo_file, &name)?;
        views::changed(text, edit, &name)
    });

    let mut shown = diff::unified(&scheme.name, None, &scheme.text);
    let mut wrote = vec![scheme.name.clone()];
    if text != was {
        shown.push_str(&diff::unified(&name, Some(&was), &text));
        wrote.push(name.clone());
    }
    let names = wrote.join(" and ");
    let shown = format!("{shown}\n{left_out}{effect}");
    if !confirm(&shown, &format!("Write {names}?")).map_err(refused)? {
        return Ok(Offered {
            text: format!("{names} not written\n"),
            ..Offered::default()
        });
    }
    repo_files::write(root, &[scheme], || {
        // Either may have changed while the questions waited: the repo file
        // names the Projects, and the Preset was fitted to the Workspace's
        // Scheme file.
        let stale = |what: &str| {
            let why = format!("{what} changed after tm asked, so no Preset was written");
            Err(refused(why))
        };
        if read_repo_file()? != was {
            return stale(&name);
        }
        if read_texts(&here.workspace.dir, None)?.workspace != before.workspace {
            return stale("the Workspace's Scheme file");
        }
        if text == was {
            return Ok(());
        }
        views::writable(repo_file, &name).map_err(refused)?;
        instructions::write(repo_file, &text, false)
            .map_err(|err| io_failed(repo_file, failed(repo_file, &err)))
    })?;
    scheme_seen::seen(here, Layer::Repo, None);
    Ok(Offered {
        text: format!("Wrote {names}\n"),
        wrote,
    })
}

/// `path` as git names it from `root`.
fn from_root(root: &Path, path: &Path) -> Result<String, String> {
    let name = path.strip_prefix(root).unwrap_or(path).to_str();
    name.map(str::to_owned)
        .ok_or_else(|| format!("{} is not UTF-8", path.display()))
}

/// `text` with each of `views` that `add` takes, and a line on each it
/// refuses.
fn with_views(
    text: &str,
    views: Vec<View>,
    add: impl Fn(&str, &ViewEdit) -> Result<String, String>,
) -> (String, String) {
    let mut text = text.to_owned();
    let mut left_out = String::new();
    for view in views {
        let name = view.name.clone();
        let edit = ViewEdit {
            was: None,
            becomes: Some(view),
        };
        match add(&text, &edit) {
            Ok(added) => text = added,
            Err(why) => {
                let _ = writeln!(left_out, "The Preset's View {name:?} is left out: {why}");
            }
        }
    }
    (text, left_out)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tm_core::Scheme;
    use tm_core::filter::{self, Context};
    use tm_core::scheme::{Category, Parents};
    use tm_store::scheme_file::{Source, resolve_all};

    use super::*;

    /// Over a Workspace Scheme file holding `workspace`.
    fn choices(workspace: Option<&str>) -> Choices {
        let texts = Texts {
            workspace: (PathBuf::new(), workspace.map(str::to_owned)),
            repo: Some((PathBuf::new(), None)),
        };
        Choices::over(&texts, &["OPS", "WEB"], "WEB")
    }

    #[test]
    fn a_preset_the_workspace_scheme_rules_out_is_left_out_saying_why() {
        let names = |choices: &Choices| -> Vec<&str> {
            choices.fit.iter().map(|preset| preset.name).collect()
        };
        assert_eq!(names(&choices(None)), ["Minimal", "Jira-style"]);
        let one = choices(Some("[remove]\ntypes = [\"story\"]\n"));
        assert_eq!(names(&one), ["Jira-style"]);
        assert!(one.unfit.contains("The Minimal Preset is left out"));
        assert!(one.unfit.contains("story"), "{}", one.unfit);
        let mut asked = String::new();
        let picked = choose(&one, "for none", &mut |question: &str| {
            question.clone_into(&mut asked);
            Ok(Some("1".to_owned()))
        });
        assert_eq!(picked.unwrap().unwrap().name, "Jira-style");
        assert!(asked.contains("The Minimal Preset is left out"), "{asked}");
    }

    fn resolved(preset: &Preset) -> Scheme {
        let text = preset.scheme("OPS2");
        assert!(!text.contains("KEY"), "{}", preset.name);
        let source = Source {
            path: Path::new("scheme.toml"),
            text: &text,
        };
        resolve_all(None, Some(source), &["OPS2"])
            .unwrap_or_else(|err| panic!("{}: {err}", preset.name))
            .of("OPS2")
            .scheme
    }

    #[test]
    fn each_preset_and_its_views_resolve_for_any_key() {
        for preset in &ALL {
            let scheme = resolved(preset);
            for issue_type in &scheme.types {
                let workflow = scheme.workflow(&issue_type.id).unwrap();
                for category in [Category::Todo, Category::Active, Category::Done] {
                    let has = workflow.of_category(category).next().is_some();
                    assert!(has, "{} {} {category:?}", preset.name, issue_type.id);
                }
            }
            for view in preset.views(None) {
                let query = filter::parse(&view.filter).unwrap();
                filter::resolve(&query, &scheme, Context { me: None })
                    .unwrap_or_else(|err| panic!("{} {}: {err}", preset.name, view.name));
                for column in &view.columns {
                    let known = (scheme.workflows.iter())
                        .any(|workflow| workflow.status(&column.status).is_some());
                    assert!(known, "{} {}", view.name, column.status);
                }
            }
        }
    }

    #[test]
    fn jira_style_holds_the_rules_the_design_states() {
        let scheme = resolved(&ALL[1]);
        let types: Vec<_> = (scheme.types.iter())
            .map(|kind| (kind.id.as_str(), kind.parents.clone()))
            .collect();
        let under = |parents: &[&str]| {
            Parents::Listed(parents.iter().map(|&parent| parent.to_owned()).collect())
        };
        assert_eq!(
            types,
            [
                ("bug", under(&["epic"])),
                ("epic", under(&[])),
                ("story", under(&["epic"])),
                ("sub_task", under(&["story", "task", "bug"])),
                ("task", under(&["epic"])),
            ]
        );
        for issue_type in &scheme.types {
            let workflow = scheme.workflow(&issue_type.id).unwrap();
            let moves: Vec<(&str, Vec<&str>)> = (workflow.statuses.iter())
                .map(|status| {
                    let to = workflow.moves_from(Some(&status.id));
                    let to = to.iter().map(|to| to.id.as_str()).collect();
                    (status.id.as_str(), to)
                })
                .collect();
            assert_eq!(
                moves,
                [
                    ("triage", vec!["todo", "cancelled"]),
                    ("todo", vec!["triage", "in_progress", "cancelled"]),
                    (
                        "in_progress",
                        vec!["todo", "in_review", "done", "cancelled"]
                    ),
                    ("in_review", vec!["in_progress", "done", "cancelled"]),
                    ("done", vec!["in_progress"]),
                    ("cancelled", vec!["todo"]),
                ],
                "{}",
                issue_type.id
            );
            let bug = issue_type.id == "bug";
            for status in &workflow.statuses {
                let needs = bug && status.category == Category::Active;
                let requires: &[&str] = if needs { &["description"] } else { &[] };
                assert_eq!(status.requires, requires, "{} {}", issue_type.id, status.id);
            }
            assert_eq!(
                issue_type.description_template.as_deref(),
                bug.then_some("Steps\n\nExpected\n\nActual\n"),
                "{}",
                issue_type.id
            );
        }
    }

    #[test]
    fn a_preset_is_chosen_by_number_or_name_and_enter_chooses_none() {
        for (typed, chosen, asked) in [
            (vec![Some("")], None, 1),
            (vec![Some("1")], Some("Minimal"), 1),
            (vec![Some("jira-STYLE")], Some("Jira-style"), 1),
            (
                vec![Some("3"), Some("jira"), Some("2")],
                Some("Jira-style"),
                3,
            ),
        ] {
            let mut answers = typed.iter();
            let mut questions = Vec::new();
            let mut prompt = |question: &str| {
                questions.push(question.to_owned());
                Ok(answers.next().unwrap().map(str::to_owned))
            };
            let preset = choose(&choices(None), "for none", &mut prompt).unwrap();
            assert_eq!(preset.map(|preset| preset.name), chosen, "{typed:?}");
            assert_eq!(questions.len(), asked, "{typed:?}");
            if asked > 1 {
                assert!(questions[1].starts_with("\"3\" is not a Preset\n"));
            }
        }
        let ended = choose(&choices(None), "for none", &mut |_: &str| Ok(None));
        assert_eq!(ended.err(), Some(stopped()));
    }
}
