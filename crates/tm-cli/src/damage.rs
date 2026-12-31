//! What `tm doctor` says of a damaged store: the records and file faults, and
//! what each backup holds of the log. A person picks the way back from those;
//! nothing here touches a backup, picks one or gives a command that would.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};
use tm_store::workspace::Workspace;
use tm_store::{Damaged, Inspection, Store};
use uuid::Uuid;

use crate::backup::{self, Backups, Listed, Standing};
use crate::error::CliError;
use crate::output::{local_time, printable};

/// How many of SQLite's findings on a damaged file the text lists. The JSON
/// holds all it gave, and it stops at 100, so no count of the rest is told.
const FAULTS_SHOWN: usize = 5;

/// What was found reading a store, and its backups when it is damaged.
pub(crate) struct Damage {
    found: Inspection,
    /// The Key of the Issue each damaged operation is on, in the same order.
    keys: Vec<Option<String>>,
    /// Whether the store was read, not its Snapshot.
    pub(crate) store_checked: bool,
    /// `None` unless the store was read and is damaged.
    backups: Option<Vec<Listed>>,
    /// `None` unless the store was read and is sound.
    pub(crate) standing: Option<Standing>,
}

/// How many operations read from the log a backup lacks, and how many it holds
/// that were not found there.
fn compare(log: &HashSet<Uuid>, backup: &HashSet<Uuid>) -> (usize, usize) {
    let only = |a: &HashSet<Uuid>, b: &HashSet<Uuid>| a.difference(b).count();
    (only(log, backup), only(backup, log))
}

impl Damage {
    /// Reads `workspace`'s store, or its Snapshot, and lists the backups when
    /// the store is damaged, or holds the newest against the log when it is
    /// sound; `store` when it opened.
    ///
    /// # Errors
    ///
    /// When the file could not be read for a reason that is not damage.
    pub(crate) fn find(
        home: &Path,
        workspace: &Workspace,
        store: Option<&Store>,
        snapshot: bool,
    ) -> Result<Self, CliError> {
        let path = if snapshot {
            workspace.snapshot_path()
        } else {
            workspace.store_path()
        };
        // Before the log: a write between the two could else back up operations
        // the log read before it lacks, which would look lost.
        let today = jiff::ZonedDateTime::now().date();
        let backups = (!snapshot).then(|| Backups::read(home, workspace.id, today));
        let found = tm_store::inspect(&path, snapshot)?;
        let standing = (backups.filter(|_| found.is_sound())).map(|read| read.against(&found.ops));
        let key = |of: &Damaged| (store?.issue(of.subject?).ok()??).key;
        let keys = found.damaged.iter().map(key).collect();
        let damaged = !snapshot && !found.is_sound();
        Ok(Self {
            found,
            keys,
            store_checked: !snapshot,
            backups: damaged.then(|| backup::list(home, workspace.id)),
            standing,
        })
    }

    /// A store that does not open because of `why`, though what `found` read
    /// of its file is sound.
    pub(crate) fn unopened(
        home: &Path,
        workspace: &Workspace,
        mut found: Inspection,
        why: String,
    ) -> Self {
        found.faults.push(why);
        Self {
            found,
            keys: Vec::new(),
            store_checked: true,
            backups: Some(backup::list(home, workspace.id)),
            standing: None,
        }
    }

    /// A Workspace whose store file is gone, with nothing to read.
    pub(crate) fn sound_so_far() -> Self {
        Self {
            found: Inspection::default(),
            keys: Vec::new(),
            store_checked: true,
            backups: None,
            standing: None,
        }
    }

    /// Whether the store was read and is sound.
    pub(crate) fn none(&self) -> bool {
        self.store_checked && self.found.is_sound()
    }

    /// What was read, for a store found sound that still does not open.
    pub(crate) fn into_found(self) -> Inspection {
        self.found
    }

    /// Whether the file is sound, so what was read of its tables is all there
    /// is.
    pub(crate) fn file_sound(&self) -> bool {
        self.found.faults.is_empty()
    }

    pub(crate) fn faults(&self) -> &[String] {
        &self.found.faults
    }

    pub(crate) fn records_json(&self) -> Value {
        let entry = |(record, key): (&Damaged, &Option<String>)| {
            json!({
                "seq": record.seq,
                "op_id": record.op_id,
                "subject": record.subject,
                "key": key,
                "kind": record.kind,
                "utc_ms": record.utc_ms,
                "reason": record.reason,
            })
        };
        let keys = self.keys.iter().chain(std::iter::repeat(&None));
        self.found.damaged.iter().zip(keys).map(entry).collect()
    }

    pub(crate) fn backups_json(&self) -> Value {
        let entry = |backup: &Listed| {
            let path = backup.path.display().to_string();
            match &backup.ops {
                Ok(ops) => {
                    let (lacks, extra) = compare(&self.found.ops, ops);
                    json!({
                        "path": path,
                        "operations": ops.len(),
                        "lacks": lacks,
                        "extra": extra,
                        "uncompared": self.found.unnamed,
                        "unread": null,
                    })
                }
                Err(why) => json!({
                    "path": path,
                    "operations": null,
                    "lacks": null,
                    "extra": null,
                    "uncompared": null,
                    "unread": why,
                }),
            }
        };
        (self.backups.as_ref()).map_or(Value::Null, |list| list.iter().map(entry).collect())
    }

    /// What is damaged, then the backups; nothing when nothing is.
    pub(crate) fn write(&self, text: &mut String) {
        if !self.store_checked {
            text.push_str(
                "only the Snapshot was read, so the store itself was not checked: run tm doctor where tm may open the store\n",
            );
        }
        let (log, file) = if self.store_checked {
            ("the log", "the database file")
        } else {
            ("the Snapshot's log", "the Snapshot's file")
        };
        if !self.found.damaged.is_empty() {
            let _ = writeln!(text, "damaged records in {log}:");
        }
        let keys = self.keys.iter().chain(std::iter::repeat(&None));
        for (record, key) in self.found.damaged.iter().zip(keys) {
            let _ = writeln!(text, "  {}", line(record, key.as_deref()));
        }
        let faults = &self.found.faults;
        if !faults.is_empty() {
            let _ = writeln!(text, "{file} is damaged:");
        }
        for fault in faults.iter().take(FAULTS_SHOWN) {
            let _ = writeln!(text, "  {}", printable(fault));
        }
        if faults.len() > FAULTS_SHOWN {
            text.push_str("  and more: tm doctor --json\n");
        }
        if !self.store_checked {
            return;
        }
        if !faults.is_empty() && self.found.log_is_sound() {
            text.push_str("every record read from the log is sound\n");
        }
        if !self.found.damaged.is_empty() {
            text.push_str("tm rebuild cannot mend the log: it needs every record\n");
        }
        if let Some(backups) = &self.backups {
            self.write_backups(text, backups);
        }
    }

    fn write_backups(&self, text: &mut String, backups: &[Listed]) {
        text.push_str(if backups.is_empty() {
            "it has no backups\n"
        } else {
            "its backups, against the records read from the log:\n"
        });
        if !backups.is_empty() && self.found.unnamed > 0 {
            let _ = writeln!(
                text,
                "  {} read without an id, so not compared",
                self.found.unnamed
            );
        }
        for backup in backups {
            let holds = match &backup.ops {
                Ok(ops) => match compare(&self.found.ops, ops) {
                    (0, 0) => "holds them all".to_owned(),
                    (0, extra) => format!("holds them all, and {extra} not found there"),
                    (lacks, 0) => format!("lacks {lacks}"),
                    (lacks, extra) => format!("lacks {lacks}, and holds {extra} not found there"),
                },
                Err(why) => printable(why),
            };
            let _ = writeln!(text, "  {}  {holds}", backup.path.display());
        }
        text.push_str(
            "an Agent stops here: a person decides what to restore, and first copies the store and its backups somewhere safe\n",
        );
    }
}

/// One damaged operation: what it is on, its kind, time and id, and why.
fn line(record: &Damaged, key: Option<&str>) -> String {
    let mut parts: Vec<String> = key.map(str::to_owned).into_iter().collect();
    parts.extend(record.kind.as_deref().map(printable));
    parts.extend(record.utc_ms.map(local_time));
    let id = record.op_id.map(|id| id.to_string());
    if let Some(id) = id.filter(|id| !record.reason.contains(id)) {
        parts.push(format!("operation {id}"));
    }
    parts.push(printable(&record.reason));
    parts.join("  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faults_past_the_first_few_are_counted_and_an_id_is_told_once() {
        let id = Uuid::from_u128(7);
        let record = |reason: String| Damaged {
            seq: 1,
            op_id: Some(id),
            subject: None,
            kind: Some("comment".into()),
            utc_ms: None,
            reason,
        };
        let ids = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        let backup = |ops| Listed {
            path: "/b.jsonl".into(),
            ops,
        };
        let damage = Damage {
            found: Inspection {
                damaged: vec![
                    record(format!("operation {id} does not match its hash")),
                    record("a UTC offset is out of range".into()),
                ],
                faults: (1..=7).map(|n| format!("fault {n}")).collect(),
                ops: ids(&[1, 2, 7]),
                ..Inspection::default()
            },
            keys: vec![Some("TM-1".into()), None],
            store_checked: true,
            backups: Some(vec![
                backup(Ok(ids(&[1, 2, 7]))),
                backup(Ok(ids(&[1, 2, 7, 8]))),
                backup(Ok(ids(&[1]))),
                backup(Ok(ids(&[1, 7, 8, 9]))),
                backup(Err("could not be read: no".into())),
            ]),
            standing: None,
        };
        let mut text = String::new();
        damage.write(&mut text);
        assert_eq!(
            text,
            format!(
                "damaged records in the log:\n  \
                 TM-1  comment  operation {id} does not match its hash\n  \
                 comment  operation {id}  a UTC offset is out of range\n\
                 the database file is damaged:\n  \
                 fault 1\n  fault 2\n  fault 3\n  fault 4\n  fault 5\n  \
                 and more: tm doctor --json\n\
                 tm rebuild cannot mend the log: it needs every record\n\
                 its backups, against the records read from the log:\n  \
                 /b.jsonl  holds them all\n  \
                 /b.jsonl  holds them all, and 1 not found there\n  \
                 /b.jsonl  lacks 2\n  \
                 /b.jsonl  lacks 1, and holds 2 not found there\n  \
                 /b.jsonl  could not be read: no\n\
                 an Agent stops here: a person decides what to restore, and first copies the \
                 store and its backups somewhere safe\n"
            )
        );
    }
}
