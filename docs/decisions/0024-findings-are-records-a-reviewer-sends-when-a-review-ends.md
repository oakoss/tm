# Findings are records a reviewer sends when a review ends

- Status: accepted
- Date: 2026-12-23
- Deciders: Jace Babin

## Context and Problem Statement

A review's findings are lost to later work: what was fixed is only in the diff, and what was rebutted or left alone, with its reason, is only in the reviewing tool. design.md plans Findings on the Issue under review and an importer for the review-cycle ledger. Read through its own tool, that ledger does not fit the plan: an entry names a path and never an Issue, 1 of 54 sampled had a line, a fixed finding is never recorded, an entry reopens after 90 days, and the oldest are dropped at a size limit. What is a Finding, and how does one reach tm?

## Decision Drivers

- Asking what past reviews said about an Issue or a file gives the whole answer, fixed findings included.
- Most findings are settled within the change they were raised on, so they must not flood Boards, `tm list` or `tm prime`.
- Sending the same review twice writes nothing the second time, and only a fix replaces a reason someone gave for not fixing.
- Every change is an operation in the log: attributed, undoable and exported ([ADR 0005](0005-operation-log-is-the-source-of-truth.md)).

## Considered Options

- **What a Finding is**: an Issue of its own type; a comment on the Issue; a record of its own, as a Gate is ([ADR 0023](0023-gates-are-records-and-a-timer-resolves-when-read.md)).
- **How one arrives**: tm reads the reviewer's ledger; the reviewer sends its findings when a review ends.

## Decision Outcome

Chosen options: **a record of its own, sent when a review ends**. An Issue would need a Key, Status and type for something usually fixed within the hour, and a comment has no state or path to search by. The end of a review is the one moment when the Issue, the lines and what was fixed are all known.

### What a Finding is

- A Finding holds its text and one or more places in one Project. It can also hold the Issue under review, the commit reviewed, a severity, a class (the general rule it is an instance of), suggested-fix text and the reviewers that raised it. What it holds is fixed when it is added; only its state changes. It has an id of its own, as a memory does.
- **A place** is a path, with a line range and the text of those lines when the reviewer gave them. The text is kept because the commit cannot be relied on: a squash merge or an amend leaves the reviewed commit, and the one that fixed the Finding, on no branch. tm keeps at most 20 lines of it per place.
- **Secrets**: the log is permanent, so `tm undo` hides a Finding but its text stays in the log, exports and backups. A reviewer reporting a secret sends the place without its line text, and never repeats the secret in the Finding's own text. tm cannot tell a secret by reading it, so the rule is the sender's.
- **Severity** is `critical`, `high`, `medium` or `low`, or absent. It is fixed rather than a Scheme field, as design.md had it, so findings from different reviewers and Projects compare. A class is free text.
- **Reviewers** are names, such as `codex` or `code-reviewer`, and there can be several. They are not Actors: the Actor is whoever wrote the operation.
- Like a comment, a Finding stays open to anyone past a Claim and does not move the Issue's version.

### States

| State | Means | Needs |
|---|---|---|
| open | not settled | nothing |
| fixed | the code changed to answer it | nothing; the commit when known |
| rebutted | it was wrong | a reason |
| accepted | it is right, and left alone on purpose | a reason |
| deferred | an Issue carries it | that Issue |

- `accepted` is new to the spec. Without it a finding left alone would be recorded as rebutted, which says it was wrong, or as deferred, which creates an Issue nobody wants.
- Deferring in tm creates an Issue, linked as derived from the one under review when there is one, or names an existing Issue. A sent Finding never creates one, so it can be deferred only by naming one.
- The state is one field, so concurrent changes merge as any single value does ([ADR 0006](0006-operation-merge-ordering-and-versioning.md)), and any state can go back to open.

### Sending a review

- `tm import --findings FILE`, or `-` for stdin, reads JSONL: one line naming the review by an id its reviewer chose, then one line per finding. [review-record.schema.json](../specs/review-record.schema.json) gives the format, so any reviewer can write it. `--dry-run` works as for other imports.
- The file is written whole, in one undoable batch, or refused whole.
- **The same finding** is the same text at the same first place's path in the same Project, ignoring whitespace. A reworded one is a new Finding: guessing at likeness would merge two that differ. `tm finding add` names what it was given and did not keep; an import, whose commit and lines usually differ, does not.
- **The same review** sent again writes nothing. The import's first operation, `mark_review`, marks the review imported on a record of its Project and id, even when no Finding changes, so the mark survives an export and restore and an undo takes it back; a Workspace's Projects keep their own marks. Each operation also carries the review as its source ([ADR 0013](0013-export-carries-the-log-and-issue-records.md)). One whose import was undone can be sent again, so a wrong file is undone, mended and imported under the same id; one that has changed otherwise, or whose Finding went when the import that added it was undone, sends what is missing alone under a new id, since the whole would count as a later review and reopen what was fixed; the import says how many of its Findings are not held.
- **A later review** that raises a held Finding changes it only where this table says so, and the import counts the rest as unchanged:

| It says | Held as open | Held as fixed | Held as rebutted, accepted or deferred |
|---|---|---|---|
| open | unchanged | reopened | unchanged |
| fixed | fixed | unchanged | fixed |
| rebutted, accepted or deferred | takes it | takes it | unchanged |

- **review-cycle** sends each finished review behind a setting that is off by default, and a failure in tm never fails a review. Its ledger stays what its reviewers are told. Nothing flows back, so a Finding settled only in tm can be raised again there.
- **The ledger** could be sent once, as a review of its own; this project's is not (amended 2026-12-31), since most of its entries hold only a path and its questions would arrive open. Rebutted entries stay rebutted, questions are open, and left-alone and deferred entries are accepted with their reason, except that a deferred entry naming an Issue of this Project is deferred to it.

### Commands and where Findings show

- `tm finding add`, `fix`, `rebut`, `accept`, `defer` and `reopen` write one. `tm findings` lists the open ones, narrowed by Issue, path, state, severity or words.
- `tm show` lists its Issue's open Findings and counts the settled ones by state. `tm list --path FILE` gives the open Issues and Findings touching a file.
- `tm prime` shows at most five open Findings on the files the checkout changes, and counts the rest; its other work to take next gives way so it keeps to its size. It asks git what changed only when a Finding is open or another session's Path Claim needs it.
- A Finding's path is from the repository's root, so `tm list --path`, `tm findings --path`, `tm prime` and the commands naming one by its id read every Project the repo maps.
- The log carries Findings through export and restore. For a records import, an export also carries each Finding on its Project's line, without removed ones, with who added and settled it and when. The import finds one by its source, on its own id or an earlier import's add, then as the same Finding when one is held on each side, recording the source on it so a later import finds it even removed. Where either side holds two alike, as a merge can leave, one with no known source is added, so exchanging exports both ways adds more. Only its state can differ: it is compared three ways, as an Issue's field is ([ADR 0013](0013-export-carries-the-log-and-issue-records.md)), and one removed here is not added again. Which reviews were sent is not carried, so one sent again after a records import counts as a later review.

### Left for later

A Finding keeps the places and commit it was sent with, and tm does not follow them as the files change. Relocation and staleness (TM-238) waited on use, and are not planned (amended 2026-12-31): after eight days all 193 Findings here were settled, so none was open for the code to move under. If Findings start staying open, they are computed on read, as a timer's end is, so showing a Finding never writes, and `tm doctor` lists a stale one without failing.

### Consequences

- Good, because the record of a review outlives the reviewing tool, with fixed findings and reasons in it.
- Good, because any reviewer, a linter included, can send findings without tm knowing about it.
- Good, because Findings stay out of Boards and the ready queue unless someone defers one.
- Bad, because review-cycle must first collect fixed findings in a structured form, which its ledger tool does not take today.
- Bad, because two records of an unfixed finding exist until reviewers read from tm, and they can disagree.
- Bad, because a reworded finding is recorded twice.
- Bad, because the operation format gains kinds a tm built before them cannot read.
- Bad, because exports and backups now hold short pieces of the code under review.
- Neutral, because a review that finds nothing leaves only its mark in the log, which no command lists, so tm does not yet say a change was reviewed and clean.
- Neutral, because lines are not followed, so a Finding's line numbers are only right at its commit, and its line text is what finds them later.

### Confirmation

A review sent twice writes nothing the second time. Each cell of the table above holds, for a Finding settled by a review and for one settled in tm. Findings survive `tm rebuild`, export and restore. `tm show` on an Issue this repository reviewed lists what the review found, fixed findings included, with nobody copying anything. Whether to build relocation was to be settled by use, and was on 2026-12-31 (see "Left for later").

## More Information

- The format was tried by hand on the reviews of TM-273 and TM-274: two of their four findings cite several places, and none of the four commits they name is on `main` or any branch once squash-merged.
- Replaces what design.md's Findings section said of severity and category as Scheme fields, the Issue as required, the review-round field, the states and the ledger importer.
