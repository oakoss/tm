# Export carries the log and Issue records; import restores the log or writes the records

- Status: accepted
- Date: 2026-10-19
- Deciders: Jace Babin

## Context and Problem Statement

design.md asks for a `tm export` that loses nothing, a `tm import` that reads a published JSONL schema adapters write, and re-runs made idempotent by `source:id`. [ADR 0010](0010-operations-record-who-an-agent-acts-for-and-undo-names-a-batch.md) routes data that must outlive a pre-v1 operation format change through export and import. The research is in [import-export.md](../research/cli/import-export.md). What does an export hold, what may import do with it, and how does a re-import treat a record that changed?

## Decision Drivers

- The log is the source of truth ([ADR 0005](0005-operation-log-is-the-source-of-truth.md)). Measured: a store rebuilt from a copied log alone reproduced `tm show --json` and `tm list --json` byte for byte, while a state snapshot already loses a retracted comment's text.
- Adapters for beads, Jira, Linear and GitHub have Issues, not operations.
- A verbatim log cannot cross an in-place format change before v1 without translation code ADR 0010 defers.
- Measured: a log copied into a Workspace with its own data took the local Project's key, and the local Project and both its Issues vanished from every list; only `tm doctor` showed it.
- An edit made in tm must not be overwritten by re-running an import.

## Considered Options

- **What an export holds**: the log; a record per Issue; both in one file.
- **Restoring into a Workspace with data**: refuse; renumber incoming Issues.
- **A re-imported record that changed**: write the fields that differ; skip it; three-way compare.
- **Where an import's provenance lives**: fields on the Issue holding its sources and what each last wrote; a source on each operation it writes.
- **Imported times and Actors**: the source's; the import's and its runner's.
- **Batches**: one per record; one per file.

## Decision Outcome

**One file, two layers.**

- `tm export` writes JSONL to stdout, in JSON mode too, since the export is itself machine-readable; a failure before it writes is the usual error document. Saving it is the caller's redirect, so tm writes nothing outside its Workspace. Every line is an object with `_type`: a `header` (format, record schema version, operation format, Workspace id, export time, counts of operations and Issues), then `project` records, then every operation as an `op` record in replay order, then one `issue` record per Issue.
- An `op` record holds every logged column verbatim, its payload as the stored string, so each `op_hash` still verifies. Lines are canonical: operations in replay order, keys in a fixed order, ids in lowercase hex, so the same log always exports the same bytes. Undo batches and the clock are local and never exported (ADR 0010, [ADR 0012](0012-a-human-undoes-their-last-command-without-naming-it.md)).
- The `issue` record is the published schema adapters write, documented with a JSON Schema in `docs/specs/`.

**Import restores a log, or writes records.**

- A file whose operation format matches this binary is restored: into a Workspace that does not exist on this machine, created under the exported id, or one already holding all of those operations, which makes it a no-op that says how many newer ones the Workspace holds. A file holding another number of operations than its header says was cut short and is refused; one whose header gives no count, as tm wrote before it kept one, is warned about. Operations are inserted verbatim, every hash is checked, the projections are rebuilt, and the clock advances past them as ADR 0006 sets out.
- Outside a repo, restore creates the exported Workspace under `TM_HOME` (default `~/.tm`), so every repo mapping it works. Inside one, the repo file's Workspace must be the exported one, or the restore is refused with `workspace_mismatch` naming both, whose fix is `tm import --records FILE`; running `tm init` before restoring lands here, since init makes a new Workspace. A command run where the repo file names a Workspace this machine lacks, as on a fresh clone, is refused with `unknown_workspace`, whose fix is `tm import FILE`; `tm init` there first asks a person at a terminal for the export and restores it.
- Into the exported Workspace when it holds operations but lacks some of the export's, restore is refused with `workspace_not_empty`, whose fix is `tm import --records FILE`. A file of another operation format is refused the same way, with the same fix.
- A restore warns that the Workspace now lives on this machine too. Until sync, two live copies of one Workspace each assign the same next Keys, the collision [ADR 0004](0004-one-authority-assigns-keys.md) exists to prevent, so the copy restored from is to be retired.
- `--records`, and every adapter, write the `issue` records as ordinary validated writes: pass one creates or updates each Issue, pass two sets parents and Links once every target exists. A `project` line creates its Project when no Project holds its key. A record from a tm export carries `tm:<Issue id>` as its source, and one naming an Issue this Workspace holds updates that Issue, so importing an older export of the same Workspace creates nothing. No import wrote that Issue's fields, so each one differing from tm is a conflict rather than a write, and nothing tm wrote since the export is overwritten. A tm export is held to its header's counts here too; one trimmed on purpose imports without its header line. History stays in the source file; the flag is the caller's choice to leave it there.
- `--dry-run` runs every check against a copy, taken in one locked read of an existing store, and writes no data; like any reader, it may leave SQLite's lock files beside the store.

**Each imported operation names its source.**

- An operation gains an optional `source`, such as `beads:tm-u8g.10`, hashed after `on_behalf_of` behind a presence byte as ADR 0010 added that field, and stored in an indexed `ops` column covered by the `ops_immutable` trigger. Only import writes it; an undo writes its inverses without one.
- A re-import finds the Issue whose `create` carries the record's source. `show --json` gives an Issue's source from its `create`.
- What the last import wrote to a field or element is the operation that wins among those on it carrying that source, folded in replay order by the ordinary merge rule, whether or not it beat tm's own writes. Being in the log, it survives rebuild, export, restore and sync, and it merges by the rules every operation does, so no separate record of it can disagree.
- A re-import compares each mapped field three ways: that value, the source's value now, and tm's value now. A field changed only in the source is written; a field changed only in tm, an undone import included, keeps tm's value; a field changed in both keeps tm's value and is reported as a conflict. When the source changed to the value tm already holds, the import still writes it, so the next comparison starts from it. A record with nothing to write is unchanged.
- A comment, which has no field to compare, carries its own source, the record's followed by `#` and the comment's id at the source. A re-import skips a comment already carrying its source and reports a changed body without writing it, since a comment is not edited. It retracts a comment gone from the source, with the comment's source, as the comment's own Actor at the import's time, and shows one again that comes back at the source, unless the write that decides whether the comment is shown, by the merge rule, is tm's rather than the import's; so a comment tm hid or showed stays as tm left it, kept like a field changed only in tm.
- A record carries its Issue's Checks, without removed ones, each with an id, its text and whether it is done (amended 2026-12-20, TM-263). A Check carries its own source, the record's followed by `#check:` and the Check's id at the source, so a comment and a Check sharing an id stay apart. A Check's text is trimmed, as `tm check` trims it, so whitespace alone is no change. A re-import adds a new Check and compares a held one's text and done three ways, as fields are, the text it was added with and unticked being the base for one the import added; it removes a Check gone from the source and restores one that comes back, unless the write that decides whether it is removed is tm's. A Check's id is its add's operation id, so a new one already done is ticked in its own batch straight after its record's fields, so no later refusal leaves it unticked. A repeated or blank Check id or a blank text is refused before anything is written, and in any tm export, where a uuid names one Check, two spellings of one id are repeated. In this Workspace's own export, which names its Checks by id, an id naming no Check on the Issue is refused rather than added.
- Each record is written as one batch per pass: its fields, comments and Checks, with the ticks of its new done Checks in a batch of their own; then what its parent and Links lose, for every record, before what they gain, so a parent or Link moving between two records never closes a cycle half moved. The import names each batch, and the undo command for each its runner can undo when the import ends.

**Imported writes carry the source's time and person.**

- An imported operation's `utc_ms` is the source's time for it, and its Actor is the source's person mapped to a tm name; its `hlc` is still when this Replica wrote it. This narrows [ADR 0006](0006-operation-merge-ordering-and-versioning.md)'s `utc_ms`, "when it happened", to when it happened at the source.
- A new Issue's `create` is written as its reporter at its `created`, and each comment as its author at its own time. Every other write is the record's `updated_by` at its `updated`; with no `updated_by`, a new Issue's writes are its reporter's, and a re-import's are whoever runs it, since the reporter need not be who changed it.
- A batch holding an operation with a source is never a bare-undo candidate, so a bare `tm undo` after an import reverts the human's own last command, not the last imported Issue. A named `tm undo <batch>` still reverts an import batch.

### Consequences

- Good, because the log layer loses nothing and serves as the switch milestone's daily backup.
- Good, because the record layer is one path for adapters, for a pre-v1 format change, and for bringing an export into a Workspace that has data.
- Good, because re-running an import never overwrites an edit made in tm, and history can say where each imported value came from.
- Bad, because the operation envelope grows by one field, which amends ADR 0010's "Nothing else joins the envelope"; before v1 the format changes in place.
- Bad, because a record import keeps current state, comments, Checks and Findings ([ADR 0024](0024-findings-are-records-a-reviewer-sends-when-a-review-ends.md)) but not history, op identity or a retracted comment's text; tm says so when a record import completes, and `--dry-run` says so before anything is written.
- Bad, because undoing a whole import takes one undo per batch, newest first, since a later batch of the import can touch what an earlier one wrote; `--dry-run` is the guard against a wrong import.
- Bad, because nothing but the warning stops a Workspace from living on two machines before sync; sync, which owns Key assignment across Replicas, is where that is prevented.
- Neutral, because a Workspace merge that renumbers incoming Keys, which ADR 0008's placement of `assigned_key` permits, is left for later.

### Confirmation

Export, restore into a Workspace this machine lacks and export again gives identical files apart from the header's time, over the rebuild property test's random logs. Restore into the exported Workspace holding other operations is `workspace_not_empty`, and into a repo mapped to another Workspace is `workspace_mismatch`; each writes nothing and names `tm import --records FILE`. A fresh clone's commands are `unknown_workspace` naming `tm import FILE`. Importing a file twice writes nothing the second time, and a field edited in tm survives a re-import whose source changed it too, reported as a conflict, including after the store is exported and restored between the two imports.

## More Information

- Amends ADR 0010's "moves through `tm export` and `tm import`": across a format change, through the records, with history left in the file.
- Amends ADR 0010's envelope: an operation's optional `source` joins it.
- Amends ADR 0012's bare-undo candidate rule: a batch holding an operation with a source is not a candidate.
- Narrows ADR 0006's `utc_ms` to when it happened at the source, for an imported operation.
- Research: [import-export.md](../research/cli/import-export.md).
- The beads adapter, `tm import --from beads`, reads `bd export` into the Project the working directory maps to and follows the research's mapping tables, with these choices:
  - A type or Status without an exact counterpart keeps the original as a `beads-type:` or `beads-status:` label; `decision` becomes `design` and `milestone` becomes `task`.
  - Priority 0 to 4 reads as urgent, high, medium, low and none, so a beads default of 2 is medium.
  - `design`, `acceptance_criteria` and `notes` fold into the description under fixed headings until Scheme fields exist.
  - The reporter is `owner`, else `created_by`; `assignee` is kept as beads writes it, not mapped to a tm identity; a close reason becomes a comment by the reporter at `closed_at`.
  - Issues are created oldest first, so Keys follow creation order. A deleted Issue, an unmapped dependency and any field tm cannot hold are counted in the output, not refused.
- The Trekker adapter, `tm import --from trekker <.trekker/trekker.db>` (amended 2026-11-02), reads Trekker's database read-only, since Trekker has no export, into the Project the working directory maps to:
  - An epic is an epic, `trekker:EPIC-n`; a task is a task, `trekker:TREK-n`, under its epic; a task with a parent task is a sub_task under it, or under its epic when the parent task is not in the database.
  - todo, in_progress, completed and wont_fix are todo, in_progress, done and cancelled; any other Status is todo with a `trekker-status:` label.
  - Priority 0 to 5 reads as urgent, high, medium, low, none and none.
  - Every tag is a label; on a task that is no sub_task, a `bug` tag also makes the type bug, else a `spike` tag makes it spike.
  - A dependency is a `blocks` Link from the task depended on. Comments keep their author and id, `trekker:TREK-n#CMT-n`.
  - A title or description decodes `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;` and `&#x27;` once (amended 2026-11-05, TM-133): Trekker stores text as given, and an Agent escaping it by mistake wrote them; any other `&` is kept.
  - It is opened read-only and read in one read transaction. A database in WAL mode, which Trekker never sets, is refused with the command that turns it back: even a read-only open of one writes `-wal` and `-shm` beside it, and does not lock out a writer.
  - What it cannot keep is counted, not kept: `rank`, the `events` audit log, a comment's edit time, an unknown priority, a parent, comment or dependency naming a row not in the database, a dependency on itself, and a sub_task's epic other than its parent task's. A database holding several Trekker projects, or a time beyond Unix seconds, is refused.
- Both adapters write a Status by its category (amended 2026-11-17, TM-236): the Status each maps to above stands for its category in the default Workflow, and the record takes the first Status of that category in its type's Workflow, so a Scheme that renames Statuses still imports. A type whose Workflow has none of that category keeps the default Workflow's id, which the write refuses, naming it.
- Both adapters fit a type the Scheme lacks (amended 2026-12-22, TM-237): the record becomes a task, or without that type the Scheme's first one other than epic, and keeps its original type as a `beads-type:` or `trekker-type:` label.
- An id at an import's source stays a lookup alias (amended 2026-11-02), so the ids old commits and notes cite keep resolving: wherever a command takes an Issue, an id such as `TREK-114` or a beads id finds the Issue imported from it, after any Key or full id that reads the same. A comment's id such as `CMT-243`, what follows its Issue's source and `#` in its own, names it only where a comment is meant: `tm show CMT-243` shows its Issue with that comment however old, and `tm comment KEY --edit CMT-243` edits it; elsewhere it is refused, pointing to `tm show`. An id imported more than once names nothing and is refused. `tm show` prints an imported comment's source id in place of its own.
