//! Questions that park an Issue on a person's decision, and their answers.

use rusqlite::{Connection, OptionalExtension, params};
use tm_core::gate::Gate;
use tm_core::op::ClaimAction;
use tm_core::scheme::WAITING_ON;
use tm_core::{Actor, Change, Op};
use uuid::Uuid;

use crate::apply::issue_project;
use crate::claim::{Claim, current};
use crate::read::{self, CommentView, Settled};
use crate::{Draft, Store, StoreError, Written};

impl Store {
    /// Asks `question` of `of` on `issue` in one batch: the question joins
    /// its comments and `waiting_on` names `of`. A Claim `held` by the asker's
    /// session is handed to its own Agent with no expiry, so no other Agent
    /// takes the work while it waits and any of the asker's sessions resumes
    /// it once answered. Checked inside the write: the Issue is open, waits
    /// on no one, and holds `held` or no live Claim.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] for a finished or already waiting Issue,
    /// [`StoreError::ClaimChanged`] when the Claim is not `held`, or as
    /// [`Store::append_all`].
    pub fn ask(
        &mut self,
        actor: &Actor,
        issue: Uuid,
        question: &str,
        options: &[String],
        of: &str,
        held: Option<&Claim>,
    ) -> Result<Vec<Op>, StoreError> {
        let project = issue_project(&self.conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
        let draft = |change| Draft {
            actor: actor.clone(),
            project,
            subject: issue,
            change,
        };
        let mut drafts = vec![
            draft(Change::Ask {
                body: question.to_owned(),
                options: options.to_vec(),
            }),
            draft(Change::AddGate {
                gate: Gate::Human { of: of.to_owned() },
            }),
        ];
        if let Some(held) = held {
            drafts.push(draft(Change::Claim {
                action: ClaimAction::Hand {
                    claim: held.id,
                    agent: held.agent.clone(),
                    ttl_ms: None,
                    note: question.to_owned(),
                },
            }));
        }
        let schemes = self.schemes.clone();
        let drafts = drafts.into_iter().map(|draft| (draft, None)).collect();
        self.append_with(drafts, |tx, now_ms| {
            if crate::shortlist::finished(tx, schemes.of_issue(tx, issue)?, issue)? {
                return Err(invalid_wait(
                    "cannot wait on anyone once the Issue is finished",
                ));
            }
            if waiting_on_now(tx, issue)?.is_some() {
                return Err(invalid_wait("already names who the Issue waits on"));
            }
            let current = current(tx, issue)?;
            let live = current.as_ref().filter(|claim| !claim.lapsed(now_ms));
            match (live, held) {
                (None, None) => Ok(Vec::new()),
                (_, Some(held)) if current.as_ref() == Some(held) => Ok(Vec::new()),
                _ => Err(StoreError::ClaimChanged(issue.into())),
            }
        })
        .map(Written::unpassed)
    }

    /// Answers `issue`'s open question `question`, the id of the operation
    /// that asked it, with `reply` in one batch: the reply joins its comments
    /// and `waiting_on` is cleared. A Claim the question handed to the asking
    /// Agent stays, for that Agent to resume.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] when the Issue no longer waits on `question`,
    /// or as [`Store::append_all`].
    pub fn answer(
        &mut self,
        actor: &Actor,
        issue: Uuid,
        question: Uuid,
        reply: &str,
    ) -> Result<Vec<Op>, StoreError> {
        let body = reply.to_owned();
        self.settle_question(actor, issue, question, Change::Answer { body })
    }

    /// Withdraws `issue`'s open question `question` with `reason`, as
    /// [`Store::answer`] answers it; only its asker may.
    ///
    /// # Errors
    ///
    /// [`StoreError::Invalid`] when the Issue no longer waits on `question`
    /// or `actor` did not ask it, or as [`Store::append_all`].
    pub fn withdraw(
        &mut self,
        actor: &Actor,
        issue: Uuid,
        question: Uuid,
        reason: &str,
    ) -> Result<Vec<Op>, StoreError> {
        let body = reason.to_owned();
        self.settle_question(actor, issue, question, Change::Withdraw { body })
    }

    fn settle_question(
        &mut self,
        actor: &Actor,
        issue: Uuid,
        question: Uuid,
        change: Change,
    ) -> Result<Vec<Op>, StoreError> {
        let project = issue_project(&self.conn, issue)?.ok_or(StoreError::UnknownIssue(issue))?;
        let draft = |change| Draft {
            actor: actor.clone(),
            project,
            subject: issue,
            change,
        };
        let drafts = vec![(draft(change), None)];
        let guard = |tx: &rusqlite::Transaction<'_>, _| {
            // That it still waits at all is the write's own check.
            let open = read::open_question(tx, issue)?.map(|asked| asked.id);
            if open != Some(question) {
                return Err(invalid_wait(
                    "changed since the question was read; read it again",
                ));
            }
            // Read inside the write, so a question reopened meanwhile is settled too.
            Ok(end_wait(tx, issue)?.into_iter().map(draft).collect())
        };
        self.append_with(drafts, guard).map(Written::unpassed)
    }

    /// `issue`'s open question: its latest question not retracted.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn open_question(&self, issue: Uuid) -> Result<Option<CommentView>, StoreError> {
        read::open_question(&self.conn, issue)
    }

    /// The answer or withdrawal settling the question that handed `claim` to
    /// its Agent, once settled.
    ///
    /// # Errors
    ///
    /// Any SQLite failure, or [`StoreError::Corrupt`] for a malformed row.
    pub fn answer_for(&self, claim: Uuid) -> Result<Option<Settled>, StoreError> {
        read::settled(&self.conn, claim)
    }
}

/// The changes that end `issue`'s wait, which settles every open question on
/// it: lifting each question's Gate, and clearing `waiting_on` where a
/// question asked before Gates set the field itself.
pub(crate) fn end_wait(conn: &Connection, issue: Uuid) -> Result<Vec<Change>, StoreError> {
    let mut stmt = conn
        .prepare("SELECT op_id FROM gates WHERE issue_id = ?1 AND type = 'human' AND NOT lifted")?;
    let gates = stmt
        .query_map([issue.as_bytes()], |row| row.get::<_, Vec<u8>>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut changes = gates
        .iter()
        .map(|gate| {
            Ok(Change::LiftGate {
                gate: crate::uuid_from(gate)?,
                lifted: true,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    if !crate::apply::field_written(conn, issue)?.is_null() {
        changes.push(crate::set(WAITING_ON, serde_json::Value::Null));
    }
    Ok(changes)
}

pub(crate) fn asked_by(question: &CommentView, actor: &Actor) -> bool {
    question.actor == actor.name() && question.on_behalf_of.as_deref() == actor.on_behalf_of()
}

fn invalid_wait(reason: &str) -> StoreError {
    StoreError::Invalid {
        field: WAITING_ON.to_owned(),
        reason: reason.to_owned(),
        valid: Vec::new(),
    }
}

fn waiting_on_now(conn: &Connection, issue: Uuid) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT txt FROM field_values WHERE issue_id = ?1 AND field = ?2",
            params![issue.as_bytes(), WAITING_ON],
            |row| row.get(0),
        )
        .optional()?)
}
