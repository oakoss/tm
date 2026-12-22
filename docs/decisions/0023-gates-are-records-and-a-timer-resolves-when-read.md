# Gates are records of their own, and a timer resolves when read

- Status: accepted
- Date: 2026-12-21
- Deciders: Jace Babin

## Context and Problem Statement

A Gate holds an Issue back on an outside event rather than on another Issue: a time passing, a person deciding, later a pull request merging or CI passing (design.md). tm has no daemon ([ADR 0001](0001-local-store-is-plain-sqlite-without-a-daemon.md)), so nothing can write an operation at the moment a time passes. How is a Gate stored, and how does one resolve?

## Decision Drivers

- The operation log is the source of truth, and a rebuild produces the same projection from the same log ([ADR 0005](0005-operation-log-is-the-source-of-truth.md), [ADR 0007](0007-the-projection-does-not-depend-on-the-scheme.md)).
- An Issue may wait on more than one outside event at once, and on kinds not built yet.
- A wait must count wherever blocking does, so one place answers why an Issue is not ready.
- Undo, history and export treat a Gate as they treat the other records on an Issue.

## Considered Options

- **Gates as records**: an operation adds a Gate to an Issue, whose id is that operation's id, and another lifts it, as Checks are kept.
- **Fields on the Issue**: a date field for a timer beside `waiting_on`.

## Decision Outcome

Chosen option: **Gates as records**, because an Issue can hold several, a new kind adds a variant rather than a field, and the merge, undo and export rules Checks already follow carry over.

- **`add_gate`** adds a Gate to its Issue; the operation's id is the Gate's id, and its payload names the kind and what it waits on. A timer waits until a UTC time.
- **`lift_gate`** lifts a Gate by hand, or puts it back, filed per Gate under one field, so concurrent lifts merge by the merge rule ([ADR 0006](0006-operation-merge-ordering-and-versioning.md)). A lift that names another Issue's Gate is set aside as not applied.
- **A timer resolves when read.** The projection stores when it ends, never that it ended; each read compares that time with the reader's clock, as a Claim's expiry is read. Nothing is written when it passes, so Replicas with different clocks may briefly disagree on whether it still holds.
- **An open Gate holds its Issue back wherever blocking counts**: the ready queue, `is:blocked`, the `[blocked by]` marker, which names the Gate, `tm next` and Short-list order. `tm start` refuses an Issue a Gate holds back. A Gate is not a Link, so it closes no cycle.
- **A question is a human Gate** naming who answers, held until lifted. Two can be open at once, after a sync or an undo; answering, withdrawing or finishing the Issue settles every one. `waiting_on` is their projection, and one function writes it, so it reads the same whatever order its sources replay in: whom the newest open human Gate waits on, else the value of the `waiting_on` field write that wins the merge rule, which a question asked before Gates left, else none. Its filters, views and checks read it as before.
- **Snooze stays apart.** It hides an Issue rather than blocking it, and may wait for activity; it shares only the reading of a time against the clock.

### Consequences

- Good, because a PR, CI or human Gate is one more kind, with the storage and holding already in place.
- Good, because a timer needs no background process and no write when it ends.
- Bad, because every read that judges readiness needs the current time, so a query of the ready queue depends on when it runs.
- Neutral, because a Gate's ending is not in the log, so history shows when a timer was set and when it was lifted by hand, not when it ran out.

## More Information

- Checks follow the same storage (`add_check` and its siblings), which this mirrors.
