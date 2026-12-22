//! The Presets `tm init` offers: a Scheme and Views written as config, so
//! everything they set stays editable (design.md, Setup wizard).

use std::fmt::Write as _;

use tm_store::view::{Column, Layout, View};

use crate::prompt::{Prompt, stopped};

pub(crate) struct Preset {
    pub(crate) name: &'static str,
    about: &'static str,
    /// The repo's Scheme file, its tables under `projects.KEY`.
    scheme: &'static str,
    /// Each View's name, filter and Statuses, which make it a Board.
    views: &'static [(&'static str, &'static str, &'static [&'static str])],
}

const ALL: [Preset; 2] = [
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

    pub(crate) fn views(&self) -> Vec<View> {
        (self.views.iter())
            .map(|&(name, filter, statuses)| View {
                name: name.to_owned(),
                filter: filter.to_owned(),
                layout: if statuses.is_empty() {
                    Layout::List
                } else {
                    Layout::Board
                },
                project: None,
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

/// Asks which Preset to install, by its number or name, until one is given
/// or Enter keeps the built-in Scheme.
pub(crate) fn choose(prompt: &mut impl Prompt) -> Result<Option<&'static Preset>, String> {
    let mut question = "Presets, each written as config you can edit:\n".to_owned();
    for (at, preset) in ALL.iter().enumerate() {
        let _ = writeln!(question, "  {}  {}: {}", at + 1, preset.name, preset.about);
    }
    question.push_str("Preset (Enter for tm's built-in types and Statuses): ");
    let mut asking = question.clone();
    loop {
        let typed = prompt(&asking)?.ok_or_else(stopped)?;
        if typed.is_empty() {
            return Ok(None);
        }
        let chosen = ALL.iter().enumerate().find(|(at, preset)| {
            typed == (at + 1).to_string() || preset.name.eq_ignore_ascii_case(&typed)
        });
        match chosen {
            Some((_, preset)) => return Ok(Some(preset)),
            None => asking = format!("{typed:?} is not a Preset\n{question}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tm_core::Scheme;
    use tm_core::filter::{self, Context};
    use tm_core::scheme::{Category, Parents};
    use tm_store::scheme_file::{Source, resolve_all};

    use super::*;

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
            for view in preset.views() {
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
            let preset = choose(&mut prompt).unwrap();
            assert_eq!(preset.map(|preset| preset.name), chosen, "{typed:?}");
            assert_eq!(questions.len(), asked, "{typed:?}");
            if asked > 1 {
                assert!(questions[1].starts_with("\"3\" is not a Preset\n"));
            }
        }
        let ended = choose(&mut |_: &str| Ok(None));
        assert_eq!(ended.err(), Some(stopped()));
    }
}
