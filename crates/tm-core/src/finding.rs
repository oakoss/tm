//! Findings (ADR 0024): what a review observation holds and the states that
//! settle one.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::{Builder, Uuid};

use crate::ProjectId;

/// The most lines of code a place keeps the text of.
pub const MAX_QUOTED_LINES: usize = 20;

/// The field a review's mark is filed under.
pub const REVIEW_FIELD: &str = "imported";

/// The most characters a Finding's text, suggestion or reason may hold.
pub const MAX_TEXT: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

impl Severity {
    pub const ALL: [Self; 4] = [Self::Critical, Self::High, Self::Medium, Self::Low];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

/// Lines `first` to `last` of a file, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lines {
    pub first: u32,
    pub last: u32,
}

/// Where in the code a Finding is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// Relative to the repository root, as [`crate::paths::normalize`] spells it.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Lines>,
    /// The text of `lines` as reviewed: the commit may be on no branch later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted: Option<String>,
}

/// What a Finding holds from the moment it is added; only its state changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub text: String,
    /// At least one; the first is where the same Finding is recognised.
    pub places: Vec<Place>,
    /// The Issue under review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<Uuid>,
    /// The commit reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    /// The general rule it is an instance of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
}

/// Whether a Finding is settled, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum State {
    #[default]
    Open,
    Fixed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// It was wrong.
    Rebutted { reason: String },
    /// It is right, and left alone on purpose.
    Accepted { reason: String },
    /// `issue` carries it.
    Deferred { issue: Uuid },
}

impl State {
    pub const NAMES: [&'static str; 5] = ["open", "fixed", "rebutted", "accepted", "deferred"];

    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Fixed { .. } => "fixed",
            Self::Rebutted { .. } => "rebutted",
            Self::Accepted { .. } => "accepted",
            Self::Deferred { .. } => "deferred",
        }
    }
}

/// What about a Finding a write can change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum Set {
    State(State),
    /// The tombstone an undo of its add leaves, keeping its record.
    Removed(bool),
}

impl Set {
    #[must_use]
    pub const fn field(&self) -> &'static str {
        match self {
            Self::State(_) => "state",
            Self::Removed(_) => "removed",
        }
    }
}

/// The record marking `review` imported into `project`: one per Project and
/// review id, so a second import finds it.
#[must_use]
pub fn review_id(project: ProjectId, review: &str) -> Uuid {
    let digest = Sha256::new()
        .chain_update(b"tm review\0")
        .chain_update(project.uuid().as_bytes())
        .chain_update(review.as_bytes())
        .finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Builder::from_custom_bytes(bytes).into_uuid()
}

/// Why a Finding or its new state cannot be written: the field and the reason.
pub type Refusal = (&'static str, String);

fn text(field: &'static str, value: &str) -> Result<(), Refusal> {
    if value.trim().is_empty() {
        return Err((field, "is blank".into()));
    }
    let count = value.chars().count();
    if count > MAX_TEXT {
        return Err((
            field,
            format!("is {count} characters; the limit is {MAX_TEXT}"),
        ));
    }
    Ok(())
}

fn place(place: &Place) -> Result<(), Refusal> {
    match crate::paths::normalize(&place.path) {
        Err(reason) => return Err(("path", reason.into())),
        Ok(path) if path != place.path => {
            return Err((
                "path",
                format!("is spelled {path} from the repository root"),
            ));
        }
        Ok(_) => {}
    }
    if let Some(Lines { first, last }) = place.lines
        && (first == 0 || last < first)
    {
        return Err((
            "lines",
            format!("{first} to {last} is not a range counted from 1"),
        ));
    }
    if let Some(quoted) = &place.quoted {
        if place.lines.is_none() {
            return Err(("quoted", "needs the lines it is the text of".into()));
        }
        text("quoted", quoted)?;
        let count = quoted.lines().count();
        if count > MAX_QUOTED_LINES {
            return Err((
                "quoted",
                format!("is {count} lines; the limit is {MAX_QUOTED_LINES}"),
            ));
        }
    }
    Ok(())
}

impl Finding {
    /// The rules a write meets, which replay does not repeat.
    ///
    /// # Errors
    ///
    /// The first field that breaks one, and why.
    pub fn check(&self) -> Result<(), Refusal> {
        text("text", &self.text)?;
        if self.places.is_empty() {
            return Err(("path", "is needed: a Finding names where it is".into()));
        }
        self.places.iter().try_for_each(place)?;
        for (field, value) in [
            ("commit", &self.commit),
            ("class", &self.class),
            ("suggestion", &self.suggestion),
        ] {
            if let Some(value) = value {
                text(field, value)?;
            }
        }
        (self.reviewers.iter()).try_for_each(|name| text("reviewer", name))
    }

    /// What makes two the same: the first place's path, and the text with
    /// its runs of whitespace read as one space.
    #[must_use]
    pub fn sameness(&self) -> (String, String) {
        let path = self.places.first().map(|place| place.path.clone());
        let words: Vec<&str> = self.text.split_whitespace().collect();
        (path.unwrap_or_default(), words.join(" "))
    }
}

impl State {
    /// Whether a Finding in this state takes `said`, which a later review, or
    /// an add of the same Finding, gives it (ADR 0024, Sending a review).
    #[must_use]
    pub const fn yields_to(&self, said: &Self) -> bool {
        match said {
            Self::Open => matches!(self, Self::Fixed { .. }),
            Self::Fixed { .. } => !matches!(self, Self::Fixed { .. }),
            Self::Rebutted { .. } | Self::Accepted { .. } | Self::Deferred { .. } => {
                matches!(self, Self::Open | Self::Fixed { .. })
            }
        }
    }

    /// As [`Finding::check`].
    ///
    /// # Errors
    ///
    /// The field that breaks a rule, and why.
    pub fn check(&self) -> Result<(), Refusal> {
        match self {
            Self::Rebutted { reason } | Self::Accepted { reason } => text("reason", reason),
            Self::Fixed {
                commit: Some(commit),
            } => text("commit", commit),
            Self::Fixed { commit: None } | Self::Open | Self::Deferred { .. } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> Place {
        Place {
            path: path.into(),
            lines: None,
            quoted: None,
        }
    }

    pub(crate) fn finding(text: &str, places: Vec<Place>) -> Finding {
        Finding {
            text: text.into(),
            places,
            issue: None,
            commit: None,
            severity: None,
            class: None,
            suggestion: None,
            reviewers: Vec::new(),
        }
    }

    #[test]
    fn a_finding_needs_text_and_a_place_in_the_repository() {
        let refused = |finding: Finding| finding.check().unwrap_err().0;
        assert_eq!(finding("wrong", vec![at("src/a.rs")]).check(), Ok(()));
        assert_eq!(refused(finding(" ", vec![at("src/a.rs")])), "text");
        assert_eq!(refused(finding("wrong", Vec::new())), "path");
        for path in ["/etc/passwd", "../a.rs", "./src/a.rs", ""] {
            assert_eq!(refused(finding("wrong", vec![at(path)])), "path", "{path}");
        }
        // Every place is held to it, not only the first.
        assert_eq!(
            refused(finding("wrong", vec![at("src/a.rs"), at("../b.rs")])),
            "path"
        );
    }

    #[test]
    fn a_place_quotes_at_most_the_limit_and_only_with_lines() {
        let quoting = |lines: Option<Lines>, count: usize| {
            let quoted = Some(vec!["x"; count].join("\n"));
            let place = Place {
                lines,
                quoted,
                ..at("a.rs")
            };
            finding("wrong", vec![place]).check().map_err(|err| err.0)
        };
        let lines = Some(Lines { first: 1, last: 30 });
        assert_eq!(quoting(lines, MAX_QUOTED_LINES), Ok(()));
        assert_eq!(quoting(lines, MAX_QUOTED_LINES + 1), Err("quoted"));
        assert_eq!(quoting(None, 1), Err("quoted"));
        assert_eq!(quoting(Some(Lines { first: 0, last: 1 }), 1), Err("lines"));
        assert_eq!(quoting(Some(Lines { first: 3, last: 2 }), 1), Err("lines"));
    }

    #[test]
    fn leaving_one_unfixed_needs_a_reason() {
        let reason = String::from(" ");
        assert!(
            State::Accepted {
                reason: reason.clone()
            }
            .check()
            .is_err()
        );
        assert!(State::Rebutted { reason }.check().is_err());
        assert_eq!(State::Fixed { commit: None }.check(), Ok(()));
    }

    #[test]
    fn every_text_is_held_to_the_same_limits() {
        let on = |value: &str| {
            let value = || value.to_owned();
            let base = || finding("wrong", vec![at("a.rs")]);
            let quoted = Place {
                lines: Some(Lines { first: 1, last: 1 }),
                quoted: Some(value()),
                ..at("a.rs")
            };
            [
                finding(&value(), vec![at("a.rs")]).check(),
                finding("wrong", vec![quoted]).check(),
                Finding {
                    commit: Some(value()),
                    ..base()
                }
                .check(),
                Finding {
                    class: Some(value()),
                    ..base()
                }
                .check(),
                Finding {
                    suggestion: Some(value()),
                    ..base()
                }
                .check(),
                Finding {
                    reviewers: vec!["codex".into(), value()],
                    ..base()
                }
                .check(),
                State::Fixed {
                    commit: Some(value()),
                }
                .check(),
                State::Rebutted { reason: value() }.check(),
                State::Accepted { reason: value() }.check(),
            ]
            .map(|checked| checked.map_err(|(field, _)| field))
        };
        let refused = [
            "text",
            "quoted",
            "commit",
            "class",
            "suggestion",
            "reviewer",
            "commit",
            "reason",
            "reason",
        ]
        .map(Err);
        assert_eq!(on(" "), refused);
        assert_eq!(on(&"x".repeat(MAX_TEXT + 1)), refused);
        assert_eq!(on(&"x".repeat(MAX_TEXT)), [Ok(()); 9]);
    }

    #[test]
    fn the_same_finding_is_its_words_at_its_first_path() {
        let one = finding("reads  the\nfile", vec![at("a.rs")]).sameness();
        assert_eq!(
            finding("reads the file", vec![at("a.rs"), at("b.rs")]).sameness(),
            one
        );
        assert_ne!(finding("reads the file", vec![at("b.rs")]).sameness(), one);
        assert_ne!(finding("reads a file", vec![at("a.rs")]).sameness(), one);
    }

    #[test]
    fn only_a_fix_changes_a_finding_left_unfixed_for_a_reason() {
        let reason = || String::from("why");
        let states = [
            State::Open,
            State::Fixed { commit: None },
            State::Rebutted { reason: reason() },
            State::Accepted { reason: reason() },
            State::Deferred { issue: Uuid::nil() },
        ];
        // A row per state said, a column per state held.
        let takes = [
            [false, true, false, false, false],
            [true, false, true, true, true],
            [true, true, false, false, false],
            [true, true, false, false, false],
            [true, true, false, false, false],
        ];
        for (said, row) in states.iter().zip(takes) {
            for (held, takes) in states.iter().zip(row) {
                assert_eq!(held.yields_to(said), takes, "{held:?} told {said:?}");
            }
        }
    }

    #[test]
    fn a_state_is_written_with_its_name() {
        let id = Uuid::from_u128(1);
        let states = [
            State::Open,
            State::Fixed { commit: None },
            State::Rebutted {
                reason: "no".into(),
            },
            State::Accepted {
                reason: "ok".into(),
            },
            State::Deferred { issue: id },
        ];
        for (state, name) in states.iter().zip(State::NAMES) {
            let json = serde_json::to_value(state).unwrap();
            assert_eq!(json["state"], name);
            assert_eq!(state.as_str(), name);
            assert_eq!(&serde_json::from_value::<State>(json).unwrap(), state);
        }
    }
}
