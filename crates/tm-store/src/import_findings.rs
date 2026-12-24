//! A review's Findings, sent by its reviewer as JSONL (ADR 0024, Sending a
//! review): a `review` line, then a `finding` line for each, written as one
//! batch whose operations carry the review as their source.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::BufRead;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tm_core::finding::{Finding, Place, Severity, State, review_id};
use tm_core::{Actor, Change, ProjectId};
use uuid::Uuid;

use crate::export::unreadable;
use crate::finding::{imported, live, reviewed, set};
use crate::{Draft, Provenance, Store, StoreError};

/// What a review's source starts with, apart from any tracker's.
const SOURCE: &str = "review:";

/// The most characters a review's id may hold.
const MAX_ID: usize = 200;

/// The first line: which review the rest are from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRecord {
    /// Chosen by the reviewer, one per review: sent again, it writes nothing.
    pub id: String,
    /// The Issue under review, for each Finding that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// The commit reviewed, for each Finding that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// When it ended, RFC 3339; now when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// A later line: a Finding, its fields named as `tm findings --json` names
/// them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingRecord {
    pub text: String,
    pub places: Vec<Place>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    /// Open when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Why, for one rebutted or accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The commit that fixed it, for one fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_in: Option<String>,
    /// The Issue that carries it, for one deferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_to: Option<String>,
}

/// What an import did with one Finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingOutcome {
    Added,
    /// Held as fixed, and raised again.
    Reopened,
    /// Held, and given the state the review says.
    Settled,
    Unchanged,
}

/// One `finding` line and the Finding it became or met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportedFinding {
    pub line: usize,
    /// None for one the Workspace lacks though it holds the review.
    pub finding: Option<Uuid>,
    pub outcome: FindingOutcome,
}

/// What [`Store::import_findings`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewImported {
    pub review: String,
    /// The Workspace held this review already, so nothing was written.
    pub held: bool,
    pub findings: Vec<ImportedFinding>,
    /// None when the review was held.
    pub batch: Option<Uuid>,
}

/// A parsed file: the review, and each Finding with its line.
struct Parsed {
    review: ReviewRecord,
    findings: Vec<(usize, FindingRecord)>,
}

impl Store {
    /// Writes the review in `input` to `project`, whole or not at all.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidExport`] naming the line that is no record or
    /// holds what a Finding may not, [`StoreError::ImportNamesNoIssue`], or as [`Store::append_all`].
    pub fn import_findings(
        &mut self,
        input: &mut dyn BufRead,
        project: ProjectId,
        runner: &Actor,
    ) -> Result<ReviewImported, StoreError> {
        self.import_findings_after(input, project, runner, || {})
    }

    /// [`Store::import_findings`], calling `read` between each read of what is
    /// held and the write planned from it.
    fn import_findings_after(
        &mut self,
        input: &mut dyn BufRead,
        project: ProjectId,
        runner: &Actor,
        mut read: impl FnMut(),
    ) -> Result<ReviewImported, StoreError> {
        let Parsed { review, findings } = parse(input)?;
        let source = format!("{SOURCE}{}", review.id);
        let findings = self.typed(&review, findings)?;
        let (now, _) = self.now()?;
        let at = crate::import::time("at", review.at.as_deref(), now)
            .map_err(|err| invalid(1, err.to_string()))?;
        crate::check_wall(at).map_err(|reason| invalid(1, format!("at: {reason}")))?;
        let mark = review_id(project, &review.id);
        loop {
            // Read before the write and again inside it, so a Finding settled
            // between the two is met as it then stands.
            let (held, before) = self.read(|store| {
                Ok::<_, StoreError>((imported(&store.conn, mark)?, live(&store.conn, project)?))
            })?;
            read();
            let (mut outcomes, changes) = plan(&findings, &before);
            if held {
                for met in &mut outcomes {
                    met.finding = met
                        .finding
                        .filter(|id| before.iter().any(|held| held.id == *id));
                    met.outcome = FindingOutcome::Unchanged;
                }
            }
            let mut done = ReviewImported {
                review: review.id.clone(),
                held,
                findings: outcomes,
                batch: None,
            };
            if held {
                return Ok(done);
            }
            // Marked even when it changes nothing, so sent again after someone
            // settles a Finding in tm it still changes nothing.
            let marked = Change::MarkReview {
                review: review.id.clone(),
                imported: true,
            };
            let drafts = std::iter::once((mark, marked))
                .chain(changes)
                .map(|(subject, change)| {
                    let draft = Draft {
                        actor: runner.clone(),
                        project,
                        subject,
                        change,
                    };
                    let source = source.clone();
                    (draft, Provenance { source, at })
                })
                .collect();
            let moved = Cell::new(false);
            let written = self.append_with(crate::imported(drafts)?, |tx, _| {
                for (line, finding, _) in &findings {
                    reviewed(tx, project, finding).map_err(|err| match err {
                        StoreError::Invalid { .. } => invalid(*line, err.to_string()),
                        err => err,
                    })?;
                }
                if imported(tx, mark)? || live(tx, project)? != before {
                    moved.set(true);
                    return Err(StoreError::Corrupt("the Findings changed".into()));
                }
                Ok(Vec::new())
            });
            match written {
                Err(_) if moved.get() => {}
                Err(err) => return Err(err),
                Ok(ops) => {
                    done.batch = ops.unpassed().first().map(|op| op.op_id);
                    return Ok(done);
                }
            }
        }
    }

    /// Each Finding as it would be written, its Issues found.
    fn typed(
        &self,
        review: &ReviewRecord,
        records: Vec<(usize, FindingRecord)>,
    ) -> Result<Vec<(usize, Finding, State)>, StoreError> {
        let under_review = (review.issue.as_deref())
            .map(|reference| self.issue_named(1, reference))
            .transpose()?;
        records
            .into_iter()
            .map(|(line, record)| {
                let state = self.state(line, &record)?;
                let issue = match record.issue.as_deref() {
                    Some(reference) => Some(self.issue_named(line, reference)?),
                    None => under_review,
                };
                let finding = Finding {
                    text: record.text.trim().to_owned(),
                    places: record.places,
                    issue,
                    commit: record.commit.or_else(|| review.commit.clone()),
                    severity: record.severity,
                    class: record.class,
                    suggestion: record.suggestion,
                    reviewers: record.reviewers,
                };
                finding
                    .check()
                    .and_then(|()| state.check())
                    .map_err(|(field, reason)| invalid(line, format!("{field} {reason}")))?;
                Ok((line, finding, state))
            })
            .collect()
    }

    fn state(&self, line: usize, record: &FindingRecord) -> Result<State, StoreError> {
        let name = record.state.as_deref().unwrap_or("open");
        let given = [
            ("reason", record.reason.is_some()),
            ("fixed_in", record.fixed_in.is_some()),
            ("deferred_to", record.deferred_to.is_some()),
        ];
        let takes = match name {
            "rebutted" | "accepted" => "reason",
            "fixed" => "fixed_in",
            "deferred" => "deferred_to",
            _ => "",
        };
        if let Some((field, _)) = given
            .iter()
            .find(|(field, given)| *given && *field != takes)
        {
            return Err(invalid(
                line,
                format!("a Finding that is {name} takes no {field}"),
            ));
        }
        let needed = |field: &str, value: &Option<String>| {
            (value.clone())
                .ok_or_else(|| invalid(line, format!("a Finding that is {name} needs {field}")))
        };
        Ok(match name {
            "open" => State::Open,
            "fixed" => State::Fixed {
                commit: record.fixed_in.clone(),
            },
            "rebutted" => State::Rebutted {
                reason: needed("reason", &record.reason)?,
            },
            "accepted" => State::Accepted {
                reason: needed("reason", &record.reason)?,
            },
            "deferred" => State::Deferred {
                issue: self.issue_named(line, &needed("deferred_to", &record.deferred_to)?)?,
            },
            _ => {
                let states = State::NAMES.join(", ");
                return Err(invalid(
                    line,
                    format!("state {name:?} is not one of {states}"),
                ));
            }
        })
    }

    /// The Issue a Key or a full id names.
    fn issue_named(&self, line: usize, reference: &str) -> Result<Uuid, StoreError> {
        let found = match Uuid::parse_str(reference) {
            Ok(id) => self.issue(id)?.map(|view| view.id),
            Err(_) => match self.issue_by_key(reference) {
                Err(StoreError::Invalid { .. }) => None,
                found => found?,
            },
        };
        found.ok_or_else(|| StoreError::ImportNamesNoIssue {
            line,
            reference: reference.to_owned(),
        })
    }
}

fn invalid(line: usize, reason: String) -> StoreError {
    StoreError::InvalidExport { line, reason }
}

/// What each Finding does to those `held`, and the changes that do it. A file
/// naming one Finding twice meets its own first mention as held.
fn plan(
    findings: &[(usize, Finding, State)],
    held: &[crate::FindingView],
) -> (Vec<ImportedFinding>, Vec<(Uuid, Change)>) {
    // Newest first, so the newest of two alike is the one met.
    let mut known: HashMap<(String, String), (Uuid, State)> = HashMap::new();
    for view in held {
        let entry = known.entry(view.finding.sameness());
        entry.or_insert((view.id, view.state.clone()));
    }
    let mut outcomes = Vec::with_capacity(findings.len());
    let mut changes = Vec::new();
    for (line, finding, state) in findings {
        let same = finding.sameness();
        let (id, outcome) = match known.get(&same) {
            Some((id, now)) if now.yields_to(state) => {
                changes.push((*id, set(state.clone())));
                let outcome = match state {
                    State::Open => FindingOutcome::Reopened,
                    _ => FindingOutcome::Settled,
                };
                (*id, outcome)
            }
            Some((id, _)) => (*id, FindingOutcome::Unchanged),
            None => {
                let id = Uuid::now_v7();
                changes.push((
                    id,
                    Change::AddFinding {
                        finding: Box::new(finding.clone()),
                    },
                ));
                if *state != State::Open {
                    changes.push((id, set(state.clone())));
                }
                (id, FindingOutcome::Added)
            }
        };
        if outcome != FindingOutcome::Unchanged {
            known.insert(same, (id, state.clone()));
        }
        outcomes.push(ImportedFinding {
            line: *line,
            finding: Some(id),
            outcome,
        });
    }
    (outcomes, changes)
}

fn parse(input: &mut dyn BufRead) -> Result<Parsed, StoreError> {
    let mut review = None;
    let mut findings = Vec::new();
    for (index, text) in input.lines().enumerate() {
        let line = index + 1;
        let text = text.map_err(StoreError::Io)?;
        if text.trim().is_empty() {
            continue;
        }
        let unfit = |err: serde_json::Error| {
            invalid(
                line,
                unreadable(&err).replace("a tm export record", "a review record"),
            )
        };
        let mut value: Value = serde_json::from_str(&text).map_err(unfit)?;
        let kind = value
            .as_object_mut()
            .and_then(|object| object.remove("_type"))
            .and_then(|kind| kind.as_str().map(str::to_owned));
        match (kind.as_deref(), &review) {
            (Some("review"), None) => {
                let record: ReviewRecord = serde_json::from_value(value).map_err(unfit)?;
                check_id(&record.id).map_err(|reason| invalid(line, reason))?;
                review = Some(record);
            }
            (Some("review"), Some(_)) => {
                return Err(invalid(
                    line,
                    "a second review; send each in its own file".into(),
                ));
            }
            (Some("finding"), Some(_)) => {
                findings.push((line, serde_json::from_value(value).map_err(unfit)?));
            }
            (_, None) => return Err(invalid(line, "the first line is not a review".into())),
            (Some(kind), Some(_)) => {
                return Err(invalid(line, format!("_type {kind:?} is not finding")));
            }
            (None, Some(_)) => return Err(invalid(line, "the line has no _type".into())),
        }
    }
    let review = review.ok_or_else(|| invalid(0, "the file is empty".into()))?;
    Ok(Parsed { review, findings })
}

fn check_id(id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("the review's id is blank".into());
    }
    if id != id.trim() || id.chars().any(char::is_control) {
        return Err("the review's id has space around it or a control character".into());
    }
    let count = id.chars().count();
    if count > MAX_ID {
        return Err(format!(
            "the review's id is {count} characters; the limit is {MAX_ID}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;
    use tm_core::finding::Lines;

    use super::*;

    const SCHEMA: &str = include_str!("../../../docs/specs/review-record.schema.json");

    fn keys(value: &Value) -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    }

    fn names(value: &Value) -> BTreeSet<String> {
        let names = value.as_array().unwrap().iter();
        names.map(|name| name.as_str().unwrap().into()).collect()
    }

    /// A store file of its own, removed when dropped.
    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("tm-findings-{}", Uuid::now_v7()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn store(&self) -> Store {
            Store::open(&self.0.join("store.db")).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn review(id: &str, state: &str) -> String {
        format!(
            "{{\"_type\":\"review\",\"id\":\"{id}\"}}\n{{\"_type\":\"finding\",\"text\":\"x\",\"places\":[{{\"path\":\"a.rs\"}}],\"state\":\"{state}\"}}\n"
        )
    }

    #[test]
    fn an_import_that_lands_between_the_read_and_the_write_is_met() {
        let jace = Actor::human("jace");
        // What lands there, and what the import then does with its Finding.
        for (other, held, outcome) in [
            (("a", "open"), true, FindingOutcome::Unchanged),
            (("b", "open"), false, FindingOutcome::Unchanged),
            (("b", "fixed"), false, FindingOutcome::Reopened),
        ] {
            let dir = Dir::new();
            let (mut store, mut beside) = (dir.store(), dir.store());
            let (project, _) = store.create_project(&jace, "CPL", "Core").unwrap();
            let mut reads = 0;
            let done = store
                .import_findings_after(&mut review("a", "open").as_bytes(), project, &jace, || {
                    reads += 1;
                    if reads == 1 {
                        let there = review(other.0, other.1);
                        beside
                            .import_findings(&mut there.as_bytes(), project, &jace)
                            .unwrap();
                    }
                })
                .unwrap();
            assert_eq!(reads, 2, "{other:?}: it reads again");
            assert_eq!(
                (done.held, done.findings[0].outcome),
                (held, outcome),
                "{other:?}"
            );
            assert_eq!(store.findings(project).unwrap().len(), 1, "{other:?}");
        }
    }

    /// Every field a full record writes, and only the required ones on a
    /// minimal. The full records are struct literals, so a new field must be
    /// set here.
    #[test]
    fn the_published_schema_matches_the_records() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        let text = |s: &str| Some(s.to_owned());
        let review = ReviewRecord {
            id: "r".into(),
            issue: text("CPL-1"),
            commit: text("abc"),
            at: text("2026-12-23T00:00:00Z"),
        };
        let place = Place {
            path: "a.rs".into(),
            lines: Some(Lines { first: 1, last: 2 }),
            quoted: text("x"),
        };
        let finding = FindingRecord {
            text: "t".into(),
            places: vec![place.clone()],
            issue: text("CPL-1"),
            commit: text("abc"),
            severity: Some(Severity::High),
            class: text("c"),
            suggestion: text("s"),
            reviewers: vec!["codex".into()],
            state: text("fixed"),
            reason: text("r"),
            fixed_in: text("def"),
            deferred_to: text("CPL-2"),
        };
        let bare_review = serde_json::from_value::<ReviewRecord>(json!({"id": "r"})).unwrap();
        let bare = json!({"text": "t", "places": [{"path": "a.rs"}]});
        let bare_finding = serde_json::from_value::<FindingRecord>(bare).unwrap();
        let json = |value: &dyn Fn() -> serde_json::Result<Value>| value().unwrap();
        for (name, full, bare) in [
            (
                "review",
                json(&|| serde_json::to_value(&review)),
                json(&|| serde_json::to_value(&bare_review)),
            ),
            (
                "finding",
                json(&|| serde_json::to_value(&finding)),
                json(&|| serde_json::to_value(&bare_finding)),
            ),
        ] {
            let of = &schema["$defs"][name];
            let typed = |mut keys: BTreeSet<String>| {
                keys.insert("_type".into());
                keys
            };
            assert_eq!(typed(keys(&full)), keys(&of["properties"]), "{name}");
            assert_eq!(typed(keys(&bare)), names(&of["required"]), "{name}");
        }
        let properties = &schema["$defs"]["finding"]["properties"];
        let place_schema = &properties["places"]["items"]["properties"];
        let place = serde_json::to_value(place).unwrap();
        assert_eq!(keys(&place), keys(place_schema));
        assert_eq!(
            keys(&place["lines"]),
            keys(&place_schema["lines"]["properties"])
        );
        assert_eq!(properties["state"]["enum"], json!(State::NAMES));
        let severities = Severity::ALL.map(Severity::as_str);
        assert_eq!(properties["severity"]["enum"], json!(severities));
        assert_eq!(
            schema["$defs"]["review"]["properties"]["id"]["maxLength"],
            MAX_ID
        );
    }
}
