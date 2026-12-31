# tm build plan

Ordered phases for building what [design.md](../specs/design.md) describes. Each phase ends in something usable and is done when its checks pass. Each phase's work is tracked in `tm` under an epic of its own ([task-tracking.md](task-tracking.md)).

## Phase 1: core store and CLI

Its checks passed on 2026-10-20, with the switch below; follow-ups found since are under `TM-72`.

- Monorepo scaffold: Cargo workspace with `tm-core`, `tm-store`, `tm-sync`, `tm-server`, `tm-tui` (internal, `publish = false`) and `tm-cli` (empty where not yet needed); bundled SQLite; the repo infrastructure copied from oakum (mise tasks, pinned toolchain, lints, cargo-deny, formatters, lefthook, cog, CI with a CI Summary gate on macOS and Linux, Renovate, contributing pages). The full list is in the description of `TM-2`.
- Snapshot tests (insta) for `--json` output, and a `clippy.toml` I/O tripwire keeping `tm-core` free of I/O, once those crates have code.
- Operation log as the source of truth, table projections in the same transaction, `tm rebuild` ([ADR 0005](../decisions/0005-operation-log-is-the-source-of-truth.md)). Settle and document the per-field merge rule and operation versioning now, though sync comes later.
- Invariants: unique operation IDs, deterministic link keys, Keys never reused, take-only-if-unclaimed.
- Workspaces, repo mapping through `.config/tm.toml`, Key assignment by the local authority ([ADR 0004](../decisions/0004-one-authority-assigns-keys.md)).
- Built-in fields and a minimal default Scheme and Workflow.
- `create`, `list`, `show`, `move`, `comment`, `ready`, `claim`, `undo`; `--json` on all of them; structured errors.
- A first cut of the filter language: field qualifiers, negation, lists, `@me`, `sort:`.
- `tm prime`, `tm export`, `tm import` with the beads adapter.
- Read-only Snapshot publishing.
- Bare `tm` without a terminal prints help.

Done when:

- a rebuild-from-log property test shows the tables match the log
- an export → import round trip loses nothing
- the 50-writer test (`BEGIN IMMEDIATE`, 5 s busy timeout) writes 500 of 500 rows on macOS and Linux CI
- a sandboxed reader's `tm list` and `tm prime` read the Snapshot under bubblewrap on Linux and sandbox-exec on macOS
- read commands meet the cold-start budget, held in CI by `mise run coldstart` on Linux and reported on macOS, whose shared runners vary too much to hold it: the median of 15 warm-cache runs of a release build, with identity read from git as a session-start hook reads it, is at most 40 ms for every read command on a 200-Issue Workspace, and on 10,000 Issues at most 60 ms for `--version`, `show` and `scheme show`, 100 ms for `prime` and 150 ms for `list` and `ready`, which grow with the Workspace; sandboxed `list` and `prime` meet the same budgets, and an ordinary write takes at most 60 ms on 200 Issues and 75 ms on 10,000 on macOS, which clones the store for the Snapshot, and 200 ms and 600 ms elsewhere, where the copy's time varies widely between CI runners

### Switch milestone: move this project from beads to tm

Done on 2026-10-20: beads' Issues were imported with `tm import --from beads`, checked against `bd list --json --all --limit 0`, and frozen as a backup. Work has been tracked in `tm` since, and the first write of each day backs the Workspace up ([ADR 0015](../decisions/0015-the-first-write-of-each-day-backs-up-its-workspace.md)). Beads stayed the fallback until the store had gone a month without data problems; its files then left the repo (`TM-74`), and its data stays where [task-tracking.md](task-tracking.md) says.

## Phase 2: agent workflow

Its checks passed on 2026-10-29 and it closed on 2026-11-05; `--watch` moved to Phase 3, and follow-ups found since are under `TM-72`.

- "On behalf of" in history; Actor detection and recording it are Phase 1 ([ADR 0010](../decisions/0010-operations-record-who-an-agent-acts-for-and-undo-names-a-batch.md)).
- Full Claims: protected fields, `--force` beyond the finishing move it already guards ([ADR 0009](../decisions/0009-claims-apply-by-compare-and-set-and-links-are-keyed-canonically.md)), version-checked writes, expiry and heartbeat, `tm start`, `tm handoff`, Path Claims.
- Short-lists and `tm next`, which takes the next Issue on the session's lists, or with no list the most urgent ready one ([ADR 0016](../decisions/0016-short-lists-order-what-to-do-next.md)).
- `tm remember`, and a `tm --help` a person can scan.
- `tm setup claude` and `tm setup codex`, showing a diff before writing.

Done when:

- the agent-usability evaluation passes: Claude and Codex, given only `tm --help`, complete a scripted set of tasks (claim the next ready Issue, hand it off, comment, record a Finding once Phase 5 lands), and every stumble is either fixed or logged as an Issue
- two agents working at once never both hold a Claim

## Phase 3: TUI first screens

Built once the CLI has settled through Phase 2 and the polish between phases, so the screens rest on commands that no longer change underneath them.

Issue list with filters, Issue detail with history, Triage, Board, ready queue, opened with `tm tui` and built as [ADR 0018](../decisions/0018-the-tui-opens-with-tm-tui-reads-the-store-and-writes-through-the-cli.md) sets out. Views defined in config. `--watch`, streaming list changes as they are written (`TM-84`), which the screens' live updates rest on. Notifications and `@mentions` (`TM-82`), and the holder's Notification of a forced write (`TM-130`), which need a screen that shows them unasked and asks which Actor a mention means when it names several; completing a mention as it is typed waits on an editor of the TUI's own (`TM-169`).

Done when daily triage and planning for this project happen in the TUI.

## Phase 4: Schemes and Workflows in full

Custom issue types and field types, requirements per status, description templates, Definition of Done, hand-ticked Checks and plan snapshots, link types with readiness options and cycle detection, gates, snooze, `tm doctor` and `tm fix`, Scheme change previews, and the setup wizard with Presets.

Done when a Jira-style Preset and a Minimal Preset both install and validate, and a Scheme change shows its impact before it is applied.

## Phase 5: git integration and Findings

Its check passed and it closed on 2026-12-31.

- `Closes` lines on the default branch close their Issues, with `tm git scan`.
- An Issue's branches and commits, with `tm show KEY --dev`.
- Findings with places and states, sent by review-cycle when a review ends ([ADR 0024](../decisions/0024-findings-are-records-a-reviewer-sends-when-a-review-ends.md)).

Moved out: the reopen suggestion to Phase 6's rule set, and the Development panel, with pull requests and CI runs, to Phase 7. Closing from other branches and git hooks wait until someone needs them. Use showed no need for following a Finding as the code moves or for flagging a merged branch whose Issue stayed open; [design.md](../specs/design.md) says why.

Done when this project's own commits and reviews flow into `tm` without manual copying.

## Phase 6: releases, automation and Checks

Components with path globs, Releases from tags, Ships in, Found in, Planned bump against bump files, release notes, Iterations, declarative automation rules with the shipped rule set, and Checks with Evidence.

Done when claude-plugins' tags and bump files produce correct Ships in values and bump-mismatch flags.

## Phase 7: search, attachments and the rest of the TUI

The search palette (fuzzy, FTS5, frecency), the full filter language, attachments, Swimlanes and per-column filters, the release view, the Development panel, the GitHub provider that gives it pull requests and CI runs, with the rule that moves an Issue to review when its pull request opens, and the dependency graph.

## Phase 8: web UI

`tm ui` on localhost with a token, TanStack DB over `tm serve`'s change stream, built on the UI component library, with shareable View URLs. Adds a dependency-review workflow (from claude-plugins) covering npm.

## Phase 9: sync (experimental)

`tm serve` as the Key authority, operation exchange, provisional Keys, `tm sync status` verified against the server, and `detach`. Sync brings tm's first credentials, so this phase removes the `rust/cleartext-logging` exclusion from `.github/workflows/codeql.yml`.

## Release tooling (before the first published version)

oakum config generated with `oakum init` (do not copy `tool-version` from ui or claude-plugins; it is deprecated), cargo-dist pinned through mise with macOS and Linux targets only, and the oakum release workflow with a GitHub App token.

v1 is Phases 1 to 8 complete with sync still experimental.
